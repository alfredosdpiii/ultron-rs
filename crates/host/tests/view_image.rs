//! Replays crates/host/fixtures/images.json from the TypeScript view_image host side.

use crate::common::{field, json_arr, json_map, parse_json, tempdir};
use host::view_image::{
    CellImages, ImageModel, ResizeLimits, ViewImageOptions, detect_image_mime_type,
};
use std::path::Path;
use ultron_json::{JsonMap, JsonValue};

fn fixture() -> Vec<JsonValue> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/images.json");
    let data = parse_json(&std::fs::read_to_string(path).unwrap());
    field(&data, "cases").as_array().unwrap().clone()
}

fn decode_base64(text: &str) -> Vec<u8> {
    ultron_encoding::decode_standard(text).expect("valid base64 fixture")
}

fn without_size(description: &str) -> String {
    let (head, tail) = description.split_once(", ").unwrap();
    let rest = tail
        .split_once(' ')
        .map_or("", |(_, unit)| unit.split_once(' ').map_or("", |(_, rest)| rest));
    format!("{head}, <size> {rest}")
}

fn options(case: &JsonValue) -> ViewImageOptions {
    let model = field(case, "vision").as_bool().map(|vision| ImageModel {
        provider: "faux".into(),
        id: "m1".into(),
        accepts_images: vision,
        resize: field(case, "resize").as_object().map(|resize| ResizeLimits {
            max_width: resize
                .get("maxWidth")
                .and_then(JsonValue::as_u64)
                .map(|val| val as u32),
            max_height: resize
                .get("maxHeight")
                .and_then(JsonValue::as_u64)
                .map(|val| val as u32),
            max_bytes: resize.get("maxBytes").and_then(JsonValue::as_f64),
            jpeg_quality: None,
        }),
    });
    ViewImageOptions {
        auto_resize: field(case, "auto_resize").as_bool().unwrap_or(true),
        model,
    }
}

fn check_image_case(dir: &Path, index: usize, case: &JsonValue) {
    let path = dir.join(format!("img-{index}"));
    if let Some(input) = field(case, "input").as_str() {
        std::fs::write(&path, decode_base64(input)).unwrap();
    }
    let mut payload = json_map([("path", JsonValue::from(path.to_str().unwrap()))]);
    if let Some(detail) = field(case, "detail").as_str() {
        payload.insert("detail".into(), JsonValue::from(detail));
    }
    let mut images = CellImages::new(options(case));
    let name = field(case, "name").as_str().unwrap();

    let reply = match images.attach(&payload) {
        Ok(reply) => reply,
        Err(error) => {
            let error = error.replace(dir.to_str().unwrap(), "<dir>");
            assert_eq!(Some(error.as_str()), field(case, "error").as_str(), "{name}");
            return;
        }
    };

    let image = &images.images[0];
    assert_eq!(image.mime_type, field(case, "mime").as_str().unwrap(), "{name}");
    let input = decode_base64(field(case, "input").as_str().unwrap());
    let same = field(case, "same_bytes").as_bool().unwrap();
    assert_eq!(image.data == input, same, "{name}");

    let got = field(&reply, "description").as_str().unwrap();
    let want = field(field(case, "reply"), "description").as_str().unwrap();
    if same {
        assert_eq!(got, want, "{name}");
    } else {
        assert_eq!(without_size(got), without_size(want), "{name}");
    }
    assert_eq!(reply.get("note"), field(case, "reply").get("note"), "{name}");
    let content = field(case, "content").as_array().unwrap();
    assert_eq!(images.text("out"), content[0].as_str().unwrap(), "{name}");
}

#[test]
fn replies_match_typescript() {
    let dir = tempdir();
    let mut checked = 0;
    for (index, case) in fixture().iter().enumerate() {
        if case.get("replies").is_some() {
            continue;
        }
        check_image_case(dir.path(), index, case);
        checked += 1;
    }
    assert_eq!(checked, 18);
}

#[test]
fn refuses_ninth_image() {
    let case = fixture()
        .into_iter()
        .find(|case| field(case, "name").as_str() == Some("per cell limit"))
        .unwrap();
    let dir = tempdir();
    let path = dir.path().join("limit");
    std::fs::write(&path, decode_base64(field(&case, "input").as_str().unwrap())).unwrap();
    let payload = json_map([("path", JsonValue::from(path.to_str().unwrap()))]);
    let mut images = CellImages::new(ViewImageOptions::default());
    let replies: Vec<JsonValue> = (0..9)
        .map(|_| match images.attach(&payload) {
            Ok(reply) => JsonValue::from(field(&reply, "description").as_str().unwrap()),
            Err(error) => JsonValue::from(format!("error: {error}")),
        })
        .collect();
    assert_eq!(json_arr(replies), *field(&case, "replies"));
}

#[test]
fn detects_types_by_content() {
    assert_eq!(detect_image_mime_type(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
    assert_eq!(detect_image_mime_type(&[0xff, 0xd8, 0xff, 0xf7]), None);

    let mut apng = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    apng.extend(b"IHDR");
    apng.extend([0; 13 + 4]);
    let png = apng.clone();
    apng.extend([0, 0, 0, 8]);
    apng.extend(b"acTL");
    assert_eq!(detect_image_mime_type(&png), Some("image/png"));
    assert_eq!(detect_image_mime_type(&apng), None);
    assert_eq!(detect_image_mime_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));

    let error = CellImages::default().attach(&JsonMap::new()).unwrap_err();
    assert_eq!(error, "view_image: path must be a non-empty string");
}
