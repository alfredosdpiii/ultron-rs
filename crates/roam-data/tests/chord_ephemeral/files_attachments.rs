use super::test_temp_dir;
use roam_data::attachments::{
    AllowAllAuthorizer, AttachmentContext, AttachmentError, AttachmentId, AttachmentLimits, AttachmentStore, ByteRange,
    ScopeAuthorizer, sha256_hex,
};
use roam_data::files::{FileErrorKind, LocalSyncFileSystem, SyncFileKind, SyncFileSystem};
use std::collections::BTreeSet;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;

pub fn safe_files_nofollow_containment_atomic_rename_and_bounded_reader() {
    let root_dir = test_temp_dir();
    let outside_dir = test_temp_dir();
    let outside_secret = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_secret, b"top-secret").expect("write outside secret");

    let fs = LocalSyncFileSystem::open(root_dir.path())
        .expect("open root fs")
        .with_max_read_bytes(16);

    assert_eq!(
        fs.join_path(&[".."]).expect_err(".. escape").kind,
        FileErrorKind::PathEscape
    );
    assert_eq!(
        fs.join_path(&["a/b"]).expect_err("slash escape").kind,
        FileErrorKind::PathEscape
    );
    assert_eq!(
        fs.read_binary_file(Path::new("../secret.txt"))
            .expect_err("parent traversal")
            .kind,
        FileErrorKind::PathEscape
    );
    assert_eq!(
        fs.read_binary_file(&outside_secret).expect_err("absolute escape").kind,
        FileErrorKind::PathEscape
    );

    symlink(&outside_secret, root_dir.path().join("leaf_link")).expect("create leaf symlink");
    symlink(outside_dir.path(), root_dir.path().join("dir_link")).expect("create dir symlink");
    assert_eq!(
        fs.read_binary_file(Path::new("leaf_link"))
            .expect_err("leaf symlink blocked")
            .kind,
        FileErrorKind::SymlinkEscape
    );
    assert_eq!(
        fs.read_binary_file(Path::new("dir_link/secret.txt"))
            .expect_err("dir symlink blocked")
            .kind,
        FileErrorKind::SymlinkEscape
    );
    assert_eq!(
        fs.open_binary_reader(Path::new("leaf_link"), true)
            .err()
            .expect("reader blocks symlink")
            .kind,
        FileErrorKind::SymlinkEscape
    );

    fs.create_dir(Path::new("nested/sub"), true).expect("create_dir");
    fs.write_file(Path::new("nested/sub/a.bin"), b"0123456789abcdefXYZ")
        .expect("atomic write");
    fs.rename_file(Path::new("nested/sub/a.bin"), Path::new("nested/sub/b.bin"))
        .expect("renameat");
    assert!(
        fs.read_binary_file(Path::new("nested/sub/a.bin"))
            .expect_err("old gone")
            .is_not_found()
    );

    let listed = fs.list_dir(Path::new("nested/sub")).expect("list_dir");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "b.bin");
    assert_eq!(listed[0].kind, SyncFileKind::File);

    let mut reader = fs
        .open_binary_reader(Path::new("nested/sub/b.bin"), true)
        .expect("open reader");
    assert_eq!(reader.size(), 19);
    assert_eq!(reader.read_at(4, 6).expect("range read"), b"456789");
    assert_eq!(reader.read_at(16, 10).expect("eof clamp"), b"XYZ");
    assert_eq!(reader.read_at(100, 4).expect("past eof"), b"");
    assert_eq!(
        reader.read_at(0, 17).expect_err("exceeds max_read_bytes").kind,
        FileErrorKind::InvalidRange
    );
    reader.close().expect("close reader");

    symlink(outside_dir.path(), root_dir.path().join("nested/sub/ext_link")).expect("nested symlink");
    fs.remove(Path::new("nested"), true, false).expect("recursive remove");
    assert!(outside_secret.exists(), "external symlink target must remain untouched");
}

pub fn attachment_store_hashing_limits_ranges_auth_and_gc() {
    let dir = test_temp_dir();
    let auth = Arc::new(
        ScopeAuthorizer::new()
            .grant_scope("alice", "team-a")
            .grant_scope("bob", "team-a")
            .mark_readonly("bob")
            .grant_scope("eve", "team-b"),
    );
    let limits = AttachmentLimits {
        max_bytes: 1_024,
        max_chunk_bytes: 300,
        max_concurrent_uploads: 2,
    };
    let store = AttachmentStore::open(dir.path(), limits, auth).expect("open store");
    let alice = AttachmentContext::new("team-a", Some("alice".to_owned()));
    let bob = AttachmentContext::new("team-a", Some("bob".to_owned()));
    let eve = AttachmentContext::new("team-b", Some("eve".to_owned()));
    let anon = AttachmentContext::new("team-a", None);

    assert!(matches!(
        store.begin_upload(&anon, "application/octet-stream", None, None, 10),
        Err(AttachmentError::Unauthorized(_))
    ));
    assert!(matches!(
        store.begin_upload(&bob, "application/octet-stream", None, None, 10),
        Err(AttachmentError::Unauthorized(_))
    ));

    assert!(matches!(
        store.begin_upload(&alice, "application/octet-stream", None, Some(2_048), 10),
        Err(AttachmentError::MaxBytesExceeded { .. })
    ));
    assert_eq!(store.active_upload_count(), 0);

    let payload: Vec<u8> = (0..700u32).map(|i| ((i * 13 + 5) & 0xff) as u8).collect();
    let expected_sha = sha256_hex(&payload);
    let mut up = store
        .begin_upload(
            &alice,
            "application/octet-stream",
            Some(expected_sha.clone()),
            Some(700),
            100,
        )
        .expect("begin upload");
    for chunk in payload.chunks(250) {
        up.write_chunk(chunk).expect("write chunk");
    }
    let (id, meta) = up.finalize().expect("finalize");
    assert_eq!(id.as_str(), expected_sha);
    assert_eq!(meta.size_bytes, 700);
    assert_eq!(meta.owner_scope, "team-a");

    assert_eq!(
        store
            .read_range(&bob, &id, ByteRange::new(100, 350))
            .expect("bob range"),
        payload[100..350]
    );
    assert!(matches!(
        store.read_range(&eve, &id, ByteRange::new(0, 10)),
        Err(AttachmentError::Unauthorized(_))
    ));
    assert!(matches!(
        store.read_range(&alice, &id, ByteRange::new(500, 400)),
        Err(AttachmentError::InvalidRange { .. })
    ));
    assert!(matches!(
        store.read_range(&alice, &id, ByteRange::new(0, 701)),
        Err(AttachmentError::InvalidRange { .. })
    ));
    assert!(matches!(
        store.read_range(&alice, &id, ByteRange::new(0, 400)),
        Err(AttachmentError::ChunkTooLarge { .. })
    ));

    let mut dl = store.open_download(&bob, &id, 128).expect("open download");
    let mut reassembled = Vec::new();
    while let Some(chunk) = dl.next_chunk().expect("next chunk") {
        assert!(chunk.len() <= 128);
        reassembled.extend_from_slice(&chunk);
    }
    assert_eq!(reassembled, payload);

    let mut up_chunk_err = store
        .begin_upload(&alice, "application/octet-stream", None, None, 200)
        .expect("begin chunk err");
    assert!(matches!(
        up_chunk_err.write_chunk(&[1u8; 301]),
        Err(AttachmentError::ChunkTooLarge { .. })
    ));
    let mut up_max_err = store
        .begin_upload(&alice, "application/octet-stream", None, None, 201)
        .expect("begin max err");
    for _ in 0..3 {
        up_max_err.write_chunk(&[2u8; 300]).expect("write 300");
    }
    assert!(matches!(
        up_max_err.write_chunk(&[2u8; 200]),
        Err(AttachmentError::MaxBytesExceeded { .. })
    ));
    assert_eq!(store.active_upload_count(), 0);

    let mut bad_digest = store
        .begin_upload(&alice, "application/octet-stream", Some("0".repeat(64)), None, 210)
        .expect("begin bad digest");
    bad_digest.write_chunk(b"hello").expect("write");
    assert!(matches!(
        bad_digest.finalize(),
        Err(AttachmentError::DigestMismatch { .. })
    ));

    let u1 = store
        .begin_upload(&alice, "application/octet-stream", None, None, 300)
        .expect("u1");
    let mut u2 = store
        .begin_upload(&alice, "application/octet-stream", None, None, 300)
        .expect("u2");
    u2.write_chunk(b"in-flight").expect("u2 chunk");
    assert!(matches!(
        store.begin_upload(&alice, "application/octet-stream", None, None, 300),
        Err(AttachmentError::TooManyConcurrentUploads { .. })
    ));

    u1.abort().expect("abort u1");
    let mut up_orphan = store
        .begin_upload(&alice, "application/octet-stream", None, None, 400)
        .expect("begin orphan");
    up_orphan.write_chunk(b"orphan-blob").expect("write orphan");
    let (orphan_id, _) = up_orphan.finalize().expect("finalize orphan");

    let staging_junk = dir.path().join("staging/u100_999.part");
    std::fs::write(&staging_junk, b"crashed-staging-bytes").expect("seed crash staging");

    let referenced: BTreeSet<AttachmentId> = [id.clone()].into_iter().collect();
    let gc_early = store.gc_orphans(&referenced, 450, 100).expect("gc early");
    assert_eq!(gc_early.staging_removed, 1);
    assert_eq!(gc_early.blobs_removed, 0);
    assert!(store.metadata(&alice, &orphan_id).is_ok());
    assert!(dir.path().join(format!("staging/{}.part", u2.upload_id())).exists());

    let gc_late = store.gc_orphans(&referenced, 600, 100).expect("gc late");
    assert_eq!(gc_late.blobs_removed, 1);
    assert_eq!(gc_late.meta_removed, 1);
    assert!(matches!(
        store.metadata(&alice, &orphan_id),
        Err(AttachmentError::NotFound(_))
    ));
    assert!(store.metadata(&alice, &id).is_ok());
    assert!(dir.path().join(format!("staging/{}.part", u2.upload_id())).exists());

    let (u2_id, _) = u2.finalize().expect("u2 still finalizes");
    assert!(store.delete(&bob, &u2_id).is_err());
    assert!(store.delete(&alice, &u2_id).expect("alice deletes"));

    let empty_dir = test_temp_dir();
    let open_store = AttachmentStore::open(
        empty_dir.path(),
        AttachmentLimits::default(),
        Arc::new(AllowAllAuthorizer),
    )
    .expect("open allow-all");
    let up_empty = open_store
        .begin_upload(&AttachmentContext::new("s", None), "text/plain", None, Some(0), 1)
        .expect("empty upload");
    let (empty_id, empty_meta) = up_empty.finalize().expect("finalize empty");
    assert_eq!(empty_meta.size_bytes, 0);
    assert_eq!(empty_id.as_str(), sha256_hex(&[]));
}
