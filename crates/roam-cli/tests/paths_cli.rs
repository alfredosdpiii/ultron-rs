//! Table tests and 15,000-op / 60-seed deterministic property fuzzer for `ultron-roam-cli`.

use roam_cli::args::{ArgsError, Command, parse_roam_args};
use roam_cli::list::{InstanceTrustStatus, ListInventory, list_instances};
use roam_cli::paths::{
    HostPlatform, InstancePaths, InstanceSelector, PathEnv, PathError, PosixLocalSocketEndpoint, ShortLinkState,
    resolve_instance_paths, short_link_dir,
};
use roam_cli::run_cli;
use roam_cli::trust::{
    PosixConfigTrustWalker, TrustError, device_policy_trust_policy, ensure_private_dir, parse_private_group,
    user_trust_policy, verify_private_dir_0700,
};
use roam_core::PiName;
use roam_core::ports::security::{
    ConfigTrustPolicy, ConfigTrustWalker, LINUX_SUN_PATH_MAX, LocalSocketConfig, LocalSocketEndpoint,
    MACOS_SUN_PATH_MAX, PeerCredentials, TrustRole,
};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tempfile::TempDir;

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn make_env(platform: HostPlatform, home: &Path, cwd: &Path, vars: &[(&str, &str)]) -> PathEnv {
    let mut map = BTreeMap::new();
    for (k, v) in vars {
        map.insert((*k).to_owned(), (*v).to_owned());
    }
    PathEnv {
        platform,
        home: home.to_path_buf(),
        cwd: cwd.to_path_buf(),
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        private_group: None,
        vars: map,
    }
}

fn short_test_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn make_private_temp_home() -> (TempDir, PathBuf) {
    let base = short_test_tmp_base();
    let td = TempDir::new_in(&base).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod tempdir");
    let home = td.path().join("h");
    fs::create_dir(&home).expect("mkdir home");
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).expect("chmod home");
    (td, home)
}

#[test]
fn table_linux_xdg_absolute_and_relative_env_vars() {
    let home = Path::new("/home/alice");
    let cwd = Path::new("/work");

    let env_default = make_env(HostPlatform::Linux, home, cwd, &[]);
    let p_default = resolve_instance_paths(&InstanceSelector::Default, &env_default).expect("resolve default");
    let p_named_default = resolve_instance_paths(
        &InstanceSelector::Named(PiName::from_str("default").expect("default name")),
        &env_default,
    )
    .expect("resolve named default");
    assert_eq!(p_default, p_named_default);
    assert_eq!(
        p_default.config_dir,
        PathBuf::from("/home/alice/.config/ultron-roam/instances/default")
    );
    assert_eq!(
        p_default.data_dir,
        PathBuf::from("/home/alice/.local/share/ultron-roam/instances/default")
    );
    assert_eq!(
        p_default.state_dir,
        PathBuf::from("/home/alice/.local/state/ultron-roam/instances/default")
    );
    assert_eq!(
        p_default.cache_dir,
        PathBuf::from("/home/alice/.cache/ultron-roam/instances/default")
    );
    assert_eq!(p_default.device_policy_dir, PathBuf::from("/etc/ultron-roam"));
    assert!(!p_default.portable);

    let env_abs = make_env(
        HostPlatform::Linux,
        home,
        cwd,
        &[
            ("XDG_CONFIG_HOME", "/srv/cfg"),
            ("XDG_DATA_HOME", "/srv/data"),
            ("XDG_STATE_HOME", "/srv/state"),
            ("XDG_CACHE_HOME", "/srv/cache"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ],
    );
    let p_abs = resolve_instance_paths(
        &InstanceSelector::Named(PiName::from_str("work-1").expect("pi name")),
        &env_abs,
    )
    .expect("resolve abs xdg");
    assert_eq!(p_abs.config_dir, PathBuf::from("/srv/cfg/ultron-roam/instances/work-1"));
    assert_eq!(p_abs.data_dir, PathBuf::from("/srv/data/ultron-roam/instances/work-1"));
    assert_eq!(
        p_abs.state_dir,
        PathBuf::from("/srv/state/ultron-roam/instances/work-1")
    );
    assert_eq!(
        p_abs.cache_dir,
        PathBuf::from("/srv/cache/ultron-roam/instances/work-1")
    );
    assert_eq!(p_abs.runtime_dir, Some(PathBuf::from("/run/user/1000/ultron-roam")));
    assert_eq!(p_abs.device_policy_dir, PathBuf::from("/etc/ultron-roam"));

    let env_rel = make_env(
        HostPlatform::Linux,
        home,
        cwd,
        &[
            ("XDG_CONFIG_HOME", "relative/cfg"),
            ("XDG_DATA_HOME", "./data"),
            ("XDG_STATE_HOME", "../state"),
            ("XDG_CACHE_HOME", ""),
            ("XDG_RUNTIME_DIR", "rel/run"),
        ],
    );
    let p_rel = resolve_instance_paths(&InstanceSelector::Default, &env_rel).expect("resolve rel xdg");
    assert_eq!(p_rel.config_dir, p_default.config_dir);
    assert_eq!(p_rel.data_dir, p_default.data_dir);
    assert_eq!(p_rel.state_dir, p_default.state_dir);
    assert_eq!(p_rel.cache_dir, p_default.cache_dir);
    assert_eq!(p_rel.runtime_dir, None);
}

#[test]
fn table_macos_library_and_windows_deferred_hook() {
    let home = Path::new("/Users/alice");
    let cwd = Path::new("/Users/alice/work");
    let env_mac = make_env(
        HostPlatform::MacOs,
        home,
        cwd,
        &[
            ("XDG_CONFIG_HOME", "/should/be/ignored"),
            ("XDG_DATA_HOME", "/should/be/ignored"),
            ("XDG_STATE_HOME", "/should/be/ignored"),
            ("XDG_CACHE_HOME", "/should/be/ignored"),
            ("DARWIN_USER_TEMP_DIR", "/var/folders/aa/bb/T"),
        ],
    );
    let p_mac = resolve_instance_paths(
        &InstanceSelector::Named(PiName::from_str("studio").expect("pi name")),
        &env_mac,
    )
    .expect("resolve macos");
    assert_eq!(
        p_mac.config_dir,
        PathBuf::from("/Users/alice/Library/Application Support/UltronRoam/config/instances/studio")
    );
    assert_eq!(
        p_mac.data_dir,
        PathBuf::from("/Users/alice/Library/Application Support/UltronRoam/instances/studio")
    );
    assert_eq!(
        p_mac.state_dir,
        PathBuf::from("/Users/alice/Library/Logs/UltronRoam/instances/studio")
    );
    assert_eq!(
        p_mac.cache_dir,
        PathBuf::from("/Users/alice/Library/Caches/UltronRoam/instances/studio")
    );
    assert_eq!(
        p_mac.device_policy_dir,
        PathBuf::from("/Library/Application Support/UltronRoam")
    );
    assert_eq!(
        p_mac.runtime_dir,
        Some(PathBuf::from("/var/folders/aa/bb/T/ultron-roam"))
    );

    let env_win = make_env(HostPlatform::WindowsHook, home, cwd, &[]);
    let err = resolve_instance_paths(&InstanceSelector::Default, &env_win).expect_err("windows deferred");
    assert_eq!(err, PathError::WindowsDeferred);
    assert!(err.to_string().contains("ERNDL-1059"));
}

#[test]
fn table_args_conflicts_unsafe_names_and_portable_dir() {
    assert_eq!(
        parse_roam_args(&sv(&["paths", "--pi", "a", "--dir", "/x"])),
        Err(ArgsError::ConflictingSelectors)
    );
    assert_eq!(
        parse_roam_args(&sv(&["list", "--pi", "alpha"])),
        Err(ArgsError::SelectorNotAllowedForList)
    );
    assert_eq!(
        parse_roam_args(&sv(&["list", "--dir", "/tmp/x"])),
        Err(ArgsError::SelectorNotAllowedForList)
    );
    assert_eq!(
        parse_roam_args(&sv(&["paths", "--pi", "alpha", "--pi=beta"])),
        Err(ArgsError::DuplicateFlag("--pi"))
    );
    assert_eq!(parse_roam_args(&sv(&["--help"])), Ok(Command::Help));
    assert_eq!(parse_roam_args(&sv(&["help"])), Ok(Command::Help));

    assert_eq!(
        parse_roam_args(&sv(&["--pi", "alpha", "paths", "--json"])),
        parse_roam_args(&sv(&["paths", "--pi=alpha", "--json"]))
    );

    for bad in [
        "",
        "..",
        "../escape",
        "/abs",
        "a/b",
        "a\\b",
        "BadUpper",
        "__proto__",
        "constructor",
        "prototype",
        "foo.__proto__",
        "-leading",
        "trailing-",
        "double--dash",
        "has space",
        "ctrl\nchar",
    ] {
        let res = parse_roam_args(&sv(&["paths", "--pi", bad]));
        assert!(
            matches!(res, Err(ArgsError::InvalidPiName { .. })),
            "expected unsafe name {bad:?} to be rejected, got {res:?}"
        );
    }

    let env = make_env(
        HostPlatform::Linux,
        Path::new("/home/alice"),
        Path::new("/home/alice"),
        &[],
    );
    assert!(matches!(
        resolve_instance_paths(&InstanceSelector::PortableDir(PathBuf::from("/")), &env),
        Err(PathError::Trust(TrustError::ForbiddenOwnPlace(_)))
    ));
    assert!(matches!(
        resolve_instance_paths(&InstanceSelector::PortableDir(PathBuf::from(".")), &env),
        Err(PathError::Trust(TrustError::ForbiddenOwnPlace(_)))
    ));
}

#[test]
fn table_0700_private_dir_and_parent_checks() {
    let (_td, home) = make_private_temp_home();
    let uid = rustix::process::getuid().as_raw();

    let data_dir = home.join("private-instance");
    let created = ensure_private_dir(&data_dir, &home, uid, None).expect("ensure 0700");
    assert_eq!(created, data_dir);
    let mode = fs::metadata(&data_dir).expect("meta").permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700);
    verify_private_dir_0700(&data_dir, uid, None).expect("0700 accepted");

    for bad_mode in [0o755, 0o770, 0o777, 0o705] {
        fs::set_permissions(&data_dir, fs::Permissions::from_mode(bad_mode)).expect("chmod bad");
        let err = verify_private_dir_0700(&data_dir, uid, None).expect_err("bad mode refused");
        assert!(
            matches!(err, TrustError::Untrusted { .. }),
            "mode {bad_mode:o}: got {err}"
        );
    }
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700)).expect("restore 0700");

    let open_parent = home.join("world-parent");
    fs::create_dir(&open_parent).expect("mkdir open_parent");
    fs::set_permissions(&open_parent, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    let child = open_parent.join("child");
    fs::create_dir(&child).expect("mkdir child");
    fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).expect("chmod child 700");
    assert!(
        verify_private_dir_0700(&child, uid, None).is_err(),
        "world-writable parent must be rejected"
    );

    fs::set_permissions(&open_parent, fs::Permissions::from_mode(0o770)).expect("chmod 770");
    let gid = rustix::process::getgid().as_raw();
    assert!(verify_private_dir_0700(&child, uid, None).is_err());
    assert!(verify_private_dir_0700(&child, uid, Some(gid)).is_ok());
    fs::set_permissions(&open_parent, fs::Permissions::from_mode(0o700)).expect("restore parent");

    let passwd = "alice:x:1000:1000:Alice:/home/alice:/bin/sh\nbob:x:1001:1001:Bob:/home/bob:/bin/sh\n";
    let exclusive_group = "alice:x:1000:\nbob:x:1001:\n";
    let shared_group = "alice:x:1000:bob\n";
    assert_eq!(parse_private_group(1000, 1000, passwd, exclusive_group), Some(1000));
    assert_eq!(parse_private_group(1000, 1000, passwd, shared_group), None);
}

#[test]
fn table_symlink_ancestor_walk_foreign_uid_sticky_loop_and_dangling() {
    let (_td, home) = make_private_temp_home();
    let uid = rustix::process::getuid().as_raw();
    let user_walker = PosixConfigTrustWalker::for_user(None);
    let user_policy = user_trust_policy(uid);

    let cfg_dir = home.join("cfg");
    fs::create_dir(&cfg_dir).expect("mkdir cfg");
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod readonly 500");
    let cfg_file = cfg_dir.join("roam.json");
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o700)).expect("chmod 700 to write");
    fs::write(&cfg_file, b"{\"port\":8799}").expect("write cfg");
    fs::set_permissions(&cfg_file, fs::Permissions::from_mode(0o400)).expect("chmod 400");
    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o500)).expect("chmod 500");

    let verified = user_walker
        .read_trusted_file(&cfg_file, TrustRole::File, &user_policy)
        .expect("read trusted readonly cfg");
    assert_eq!(verified.bytes, b"{\"port\":8799}");
    assert_eq!(
        fs::metadata(&cfg_dir).expect("meta").permissions().mode() & 0o7777,
        0o500
    );

    let device_walker = PosixConfigTrustWalker::for_device_policy();
    let root_policy = device_policy_trust_policy();
    if Path::new("/etc/hosts").is_file() {
        let hosts = device_walker
            .read_trusted_file(Path::new("/etc/hosts"), TrustRole::File, &root_policy)
            .expect("root-owned /etc/hosts admitted");
        assert!(!hosts.bytes.is_empty());

        let user_link_to_hosts = home.join("hosts-link");
        symlink("/etc/hosts", &user_link_to_hosts).expect("symlink to hosts");
        let err = device_walker
            .read_trusted_file(&user_link_to_hosts, TrustRole::File, &root_policy)
            .expect_err("user-owned symlink refused under root-only policy");
        assert!(err.message.contains("not owned by trusted uids"), "got {err}");
    }

    let real_target = home.join("real-target");
    fs::create_dir(&real_target).expect("mkdir target");
    fs::set_permissions(&real_target, fs::Permissions::from_mode(0o700)).expect("chmod 700");
    let link_anc = home.join("sym-ancestor");
    symlink(&real_target, &link_anc).expect("symlink ancestor");
    let foreign_policy = ConfigTrustPolicy::for_owners(vec![uid.saturating_add(1)]);
    let err = user_walker
        .walk_existing_ancestors(&link_anc.join("instances/default"), &foreign_policy, TrustRole::Listing)
        .expect_err("foreign UID symlink ancestor rejected");
    assert!(matches!(err, TrustError::Untrusted { .. }), "got {err:?}");

    let sticky_dir = home.join("sticky");
    fs::create_dir(&sticky_dir).expect("mkdir sticky");
    fs::set_permissions(&sticky_dir, fs::Permissions::from_mode(0o1777)).expect("chmod 1777");
    let inside_sticky = sticky_dir.join("owned");
    fs::create_dir(&inside_sticky).expect("mkdir owned");
    fs::set_permissions(&inside_sticky, fs::Permissions::from_mode(0o700)).expect("chmod 700");

    assert!(user_walker.verify_directory_listing(&sticky_dir, &user_policy).is_err());
    assert!(
        user_walker
            .verify_directory_listing(&inside_sticky, &user_policy)
            .is_ok()
    );

    let loop_a = home.join("loop-a");
    let loop_b = home.join("loop-b");
    symlink(&loop_b, &loop_a).expect("symlink a->b");
    symlink(&loop_a, &loop_b).expect("symlink b->a");
    let loop_err = user_walker
        .walk_existing_ancestors(&loop_a.join("child"), &user_policy, TrustRole::Listing)
        .expect_err("loop rejected");
    assert!(matches!(loop_err, TrustError::SymlinkLoop { .. }), "got {loop_err:?}");

    let dangling = home.join("dangling");
    symlink(home.join("does-not-exist-target"), &dangling).expect("dangling symlink");
    let dang_err = user_walker
        .walk_existing_ancestors(&dangling.join("child"), &user_policy, TrustRole::Listing)
        .expect_err("dangling rejected");
    assert!(matches!(dang_err, TrustError::DanglingSymlink(_)), "got {dang_err:?}");

    fs::set_permissions(&cfg_dir, fs::Permissions::from_mode(0o700)).expect("restore cfg dir");
    fs::set_permissions(&sticky_dir, fs::Permissions::from_mode(0o700)).expect("restore sticky dir");
}

#[test]
fn table_socket_length_limits_103_108_stale_links_and_peer_cred() {
    let (_td, home) = make_private_temp_home();
    let uid = rustix::process::getuid().as_raw();
    let rt_base = home.join("rt");
    fs::create_dir(&rt_base).expect("mkdir rt");
    fs::set_permissions(&rt_base, fs::Permissions::from_mode(0o700)).expect("chmod rt 700");

    let make_sock = |total_len: usize| -> PathBuf {
        let prefix = "/a/";
        let suffix = "/server.sock";
        let pad = total_len.saturating_sub(prefix.len() + suffix.len());
        PathBuf::from(format!("{prefix}{}{suffix}", "x".repeat(pad)))
    };

    let check_limit = |len: usize, max: usize, expect_short: bool| {
        let cfg = LocalSocketConfig {
            socket_path: make_sock(len),
            runtime_dir: Some(rt_base.join("ultron-roam")),
            max_sun_path_bytes: max,
            required_dir_mode: 0o700,
        };
        assert_eq!(cfg.needs_short_link(), expect_short, "len={len} max={max}");
    };
    check_limit(LINUX_SUN_PATH_MAX - 1, LINUX_SUN_PATH_MAX, false);
    check_limit(LINUX_SUN_PATH_MAX, LINUX_SUN_PATH_MAX, true);
    check_limit(MACOS_SUN_PATH_MAX - 1, MACOS_SUN_PATH_MAX, false);
    check_limit(MACOS_SUN_PATH_MAX, MACOS_SUN_PATH_MAX, true);

    let deep_dir = home.join("segment-a".repeat(12));
    fs::create_dir_all(&deep_dir).expect("mkdir deep");
    fs::set_permissions(&deep_dir, fs::Permissions::from_mode(0o700)).expect("chmod deep 700");
    let deep_sock = deep_dir.join("server.sock");
    assert!(deep_sock.as_os_str().len() > LINUX_SUN_PATH_MAX);

    let rt_dir = rt_base.join("ultron-roam");
    let cfg = LocalSocketConfig {
        socket_path: deep_sock,
        runtime_dir: Some(rt_dir.clone()),
        max_sun_path_bytes: LINUX_SUN_PATH_MAX,
        required_dir_mode: 0o700,
    };
    let endpoint = PosixLocalSocketEndpoint::new(cfg.clone(), uid, None);

    assert!(matches!(
        endpoint.inspect_short_link(),
        Ok(ShortLinkState::Missing { .. })
    ));

    ensure_private_dir(&rt_dir, &home, uid, None).expect("ensure rt_dir");
    let link_path = short_link_dir(&rt_dir, &deep_dir);
    symlink(home.join("stale-wrong-target"), &link_path).expect("plant stale link");

    assert!(matches!(
        endpoint.inspect_short_link(),
        Ok(ShortLinkState::Stale { .. })
    ));
    assert!(endpoint.effective_bind_path().is_err());

    let foreign_ep = PosixLocalSocketEndpoint::new(cfg, uid.saturating_add(1), None);
    let foreign_err = foreign_ep.inspect_short_link().expect_err("foreign link refused");
    assert!(foreign_err.message.contains("not owned") || foreign_err.message.contains("owned by uid"));

    let repaired = endpoint.ensure_short_link(&home).expect("repair stale link");
    assert!(repaired.as_os_str().len() < LINUX_SUN_PATH_MAX);
    assert!(matches!(
        endpoint.inspect_short_link(),
        Ok(ShortLinkState::Ready { .. })
    ));
    assert_eq!(endpoint.effective_bind_path().expect("effective bind"), repaired);

    assert!(
        endpoint
            .verify_peer(PeerCredentials {
                uid,
                gid: 0,
                pid: Some(42)
            })
            .is_ok()
    );
    assert!(
        endpoint
            .verify_peer(PeerCredentials {
                uid: uid.saturating_add(1),
                gid: 0,
                pid: Some(42)
            })
            .is_err()
    );
}

#[test]
fn table_readonly_paths_and_list_never_initialize_or_chmod() {
    let (_td, home) = make_private_temp_home();
    let rt = home.join("run");
    fs::create_dir(&rt).expect("mkdir rt");
    fs::set_permissions(&rt, fs::Permissions::from_mode(0o700)).expect("chmod rt");

    let env = make_env(
        HostPlatform::Linux,
        &home,
        &home,
        &[("XDG_RUNTIME_DIR", rt.to_str().expect("utf8"))],
    );

    let out_paths = run_cli(&sv(&["paths", "--json"]), &env);
    assert_eq!(out_paths.exit_code, 0, "stderr: {}", out_paths.stderr);
    let parsed_paths: InstancePaths = serde_json::from_str(&out_paths.stdout).expect("parse paths json");
    assert_eq!(parsed_paths.instance_name.as_deref(), Some("default"));

    let out_list = run_cli(&sv(&["list", "--json"]), &env);
    assert_eq!(out_list.exit_code, 0, "stderr: {}", out_list.stderr);
    let parsed_list: ListInventory = serde_json::from_str(&out_list.stdout).expect("parse list json");
    assert!(parsed_list.instances.is_empty());

    let entries: Vec<String> = fs::read_dir(&home)
        .expect("read home")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["run"]);

    let uid = env.uid;
    let alpha_paths = resolve_instance_paths(
        &InstanceSelector::Named(PiName::from_str("alpha").expect("alpha")),
        &env,
    )
    .expect("alpha paths");
    ensure_private_dir(&alpha_paths.data_dir, &home, uid, None).expect("mkdir alpha data");
    fs::create_dir(alpha_paths.data_dir.join("server")).expect("mkdir server");
    fs::create_dir_all(&alpha_paths.config_dir).expect("mkdir alpha cfg");
    fs::set_permissions(&alpha_paths.config_dir, fs::Permissions::from_mode(0o500)).expect("chmod 500 cfg");

    let beta_paths = resolve_instance_paths(&InstanceSelector::Named(PiName::from_str("beta").expect("beta")), &env)
        .expect("beta paths");
    fs::create_dir_all(&beta_paths.data_dir).expect("mkdir beta data");
    fs::set_permissions(&beta_paths.data_dir, fs::Permissions::from_mode(0o755)).expect("chmod 755 beta");

    let inv = list_instances(&env).expect("list instances");
    assert_eq!(inv.instances.len(), 2);
    assert_eq!(inv.instances[0].name, "alpha");
    assert_eq!(inv.instances[0].status, InstanceTrustStatus::Ready);
    assert!(inv.instances[0].initialized);
    assert!(inv.instances[0].config_exists);
    assert_eq!(inv.instances[1].name, "beta");
    assert_eq!(inv.instances[1].status, InstanceTrustStatus::Untrusted);
    assert!(inv.instances[1].error.as_deref().unwrap_or("").contains("0700"));

    let out_alpha = run_cli(&sv(&["paths", "--pi", "alpha", "--json"]), &env);
    assert_eq!(out_alpha.exit_code, 0, "stderr: {}", out_alpha.stderr);
    assert_eq!(
        fs::metadata(&alpha_paths.config_dir)
            .expect("meta")
            .permissions()
            .mode()
            & 0o7777,
        0o500
    );
    fs::set_permissions(&alpha_paths.config_dir, fs::Permissions::from_mode(0o700)).expect("restore cfg");
}

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9e37_79b9_7f4a_7c15 } else { seed })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick<'a, T>(&mut self, slice: &'a [T]) -> &'a T {
        &slice[(self.next() as usize) % slice.len()]
    }
}

fn gen_valid_name(rng: &mut XorShift64) -> PiName {
    const SEG_A: [&str; 6] = ["alpha", "beta", "prod", "dev", "eu", "node"];
    const SEG_B: [&str; 6] = ["0", "1", "west", "main", "edge", "2b"];
    let s = if rng.next() % 3 == 0 {
        format!("{}.{}-{}", rng.pick(&SEG_A), rng.pick(&SEG_A), rng.pick(&SEG_B))
    } else {
        format!("{}-{}", rng.pick(&SEG_A), rng.pick(&SEG_B))
    };
    PiName::from_str(&s).expect("generated valid PiName")
}

#[test]
fn property_fuzzer_60_seeds_15000_ops() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 250;
    const BAD_NAMES: [&str; 12] = [
        "",
        "..",
        "../pwn",
        "/etc",
        "a/b",
        "a\\b",
        "UPPER",
        "__proto__",
        "constructor",
        "prototype",
        "-bad",
        "a--b",
    ];
    const XDG_SAMPLES: [&str; 6] = [
        "/opt/xdg-a",
        "/var/local/xdg-b",
        "relative/xdg",
        "./rel",
        "",
        "/srv/deep/xdg/root",
    ];

    let (_td, fs_home) = make_private_temp_home();
    let uid = rustix::process::getuid().as_raw();
    let user_walker = PosixConfigTrustWalker::for_user(None);
    let user_policy = user_trust_policy(uid);

    let good_dir = fs_home.join("good");
    fs::create_dir(&good_dir).expect("mkdir good");
    fs::set_permissions(&good_dir, fs::Permissions::from_mode(0o700)).expect("chmod good");
    let bad_777 = fs_home.join("bad777");
    fs::create_dir(&bad_777).expect("mkdir bad777");
    fs::set_permissions(&bad_777, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    let bad_link = fs_home.join("link-to-bad777");
    symlink(&bad_777, &bad_link).expect("symlink bad");
    let good_link = fs_home.join("link-to-good");
    symlink(&good_dir, &good_link).expect("symlink good");
    let dangling_link = fs_home.join("link-dangling");
    symlink(fs_home.join("nowhere"), &dangling_link).expect("symlink dangling");

    let mut total_ops = 0usize;
    for seed in 1..=SEEDS {
        let mut rng = XorShift64::new(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.next() % 6;
            match op {
                0 => {
                    // Distinct named instances never share data_dir, socket_path, or short_socket_link
                    let n1 = gen_valid_name(&mut rng);
                    let mut n2 = gen_valid_name(&mut rng);
                    if n1 == n2 {
                        n2 = PiName::from_str(&format!("{}-alt", n1.as_str())).expect("alt name");
                    }
                    let platform = if rng.next() % 2 == 0 {
                        HostPlatform::Linux
                    } else {
                        HostPlatform::MacOs
                    };
                    let xcfg = *rng.pick(&XDG_SAMPLES);
                    let xdata = *rng.pick(&XDG_SAMPLES);
                    let xrun = if rng.next() % 2 == 0 { "/run/u" } else { "rel/run" };
                    let env = make_env(
                        platform,
                        Path::new("/home/fuzz"),
                        Path::new("/home/fuzz/work"),
                        &[
                            ("XDG_CONFIG_HOME", xcfg),
                            ("XDG_DATA_HOME", xdata),
                            ("XDG_RUNTIME_DIR", xrun),
                            ("DARWIN_USER_TEMP_DIR", "/var/folders/x/T"),
                        ],
                    );
                    let p1 = resolve_instance_paths(&InstanceSelector::Named(n1), &env).expect("p1");
                    let p2 = resolve_instance_paths(&InstanceSelector::Named(n2), &env).expect("p2");
                    assert_ne!(p1.data_dir, p2.data_dir);
                    assert_ne!(p1.socket_path, p2.socket_path);
                    if let (Some(s1), Some(s2)) = (&p1.short_socket_link, &p2.short_socket_link) {
                        assert_ne!(s1, s2);
                    }
                    assert!(p1.agent_hidden_roots.contains(&p1.data_dir));
                    assert!(p1.agent_hidden_roots.contains(&p1.state_dir));
                    assert!(p1.agent_hidden_roots.contains(&p1.cache_dir));
                    // Device policy dir never influenced by env vars
                    let expected_policy = match platform {
                        HostPlatform::Linux => Path::new("/etc/ultron-roam"),
                        HostPlatform::MacOs => Path::new("/Library/Application Support/UltronRoam"),
                        HostPlatform::WindowsHook => unreachable!(),
                    };
                    assert_eq!(p1.device_policy_dir, expected_policy);
                    // macOS must ignore XDG vars
                    if platform == HostPlatform::MacOs {
                        assert!(
                            p1.data_dir
                                .starts_with("/home/fuzz/Library/Application Support/UltronRoam")
                        );
                    }
                }
                1 => {
                    // Unsafe names always rejected by CLI parser
                    let bad = *rng.pick(&BAD_NAMES);
                    assert!(parse_roam_args(&sv(&["paths", "--pi", bad])).is_err());
                }
                2 => {
                    // Default == Named("default") invariant
                    let platform = if rng.next() % 2 == 0 {
                        HostPlatform::Linux
                    } else {
                        HostPlatform::MacOs
                    };
                    let env = make_env(
                        platform,
                        Path::new("/home/fuzz"),
                        Path::new("/home/fuzz"),
                        &[("XDG_DATA_HOME", *rng.pick(&XDG_SAMPLES))],
                    );
                    let d1 = resolve_instance_paths(&InstanceSelector::Default, &env).expect("def");
                    let d2 = resolve_instance_paths(
                        &InstanceSelector::Named(PiName::from_str("default").expect("default")),
                        &env,
                    )
                    .expect("named def");
                    assert_eq!(d1, d2);
                }
                3 => {
                    // Portable dir socket length limit triggers short_socket_link at exact platform threshold
                    let platform = if rng.next() % 2 == 0 {
                        HostPlatform::Linux
                    } else {
                        HostPlatform::MacOs
                    };
                    let seg_len = 1 + ((rng.next() as usize) % 130);
                    let dir = PathBuf::from(format!("/p/{}", "a".repeat(seg_len)));
                    let env = make_env(
                        platform,
                        Path::new("/home/fuzz"),
                        Path::new("/home/fuzz"),
                        &[("XDG_RUNTIME_DIR", "/run/u"), ("DARWIN_USER_TEMP_DIR", "/var/t")],
                    );
                    let p = resolve_instance_paths(&InstanceSelector::PortableDir(dir), &env).expect("portable");
                    let needs = p.socket_path.as_os_str().len() >= platform.max_sun_path_bytes();
                    assert_eq!(p.short_socket_link.is_some(), needs);
                    assert!(p.portable);
                    assert_eq!(p.instance_name, None);
                }
                4 => {
                    // Windows hook always defers with ERNDL-1059
                    let env = make_env(
                        HostPlatform::WindowsHook,
                        Path::new("/home/fuzz"),
                        Path::new("/home/fuzz"),
                        &[],
                    );
                    assert_eq!(
                        resolve_instance_paths(&InstanceSelector::Default, &env),
                        Err(PathError::WindowsDeferred)
                    );
                }
                _ => {
                    // Real filesystem symlink-ancestor checks
                    match rng.next() % 4 {
                        0 => assert!(
                            user_walker
                                .walk_existing_ancestors(&good_link.join("sub/inst"), &user_policy, TrustRole::Listing)
                                .is_ok()
                        ),
                        1 => assert!(
                            user_walker
                                .walk_existing_ancestors(&bad_link.join("sub/inst"), &user_policy, TrustRole::Listing)
                                .is_err()
                        ),
                        2 => assert!(
                            user_walker
                                .walk_existing_ancestors(&dangling_link.join("sub"), &user_policy, TrustRole::Listing)
                                .is_err()
                        ),
                        _ => {
                            let foreign = ConfigTrustPolicy::for_owners(vec![uid.saturating_add(1)]);
                            assert!(
                                user_walker
                                    .walk_existing_ancestors(&good_link.join("sub"), &foreign, TrustRole::Listing)
                                    .is_err()
                            );
                        }
                    }
                }
            }
        }
    }

    fs::set_permissions(&bad_777, fs::Permissions::from_mode(0o700)).expect("restore 777");
    assert_eq!(total_ops, 15_000);
}
