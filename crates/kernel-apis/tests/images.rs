//! `images.generate` / `images.models` (kernel_apis::images) against a 127.0.0.1 fake of OpenRouter's chat-completions
//! images endpoint, through the real HTTP transport: the request the ported images API sends, the files the module
//! saves and the errors a cell sees.

use crate::common::JsonExt;
use kernel::{HostHandler, Signal};
use kernel_apis::images::DEFAULT_IMAGE_MODEL;
use kernel_apis::{ImagesConfig, ImagesModule, KernelApis};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// One recorded request: the path, the headers (lowercase names) and the JSON body.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: Vec<(String, String)>,
    body: JsonValue,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

fn read_headers(reader: &mut BufReader<TcpStream>) -> (Vec<(String, String)>, usize) {
    let mut headers = Vec::new();
    let mut length = 0;

    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        let Some((name, val)) = header.split_once(':') else {
            continue;
        };
        let key = name.trim().to_ascii_lowercase();
        let value = val.trim().to_string();
        if key == "content-length" {
            length = value.parse().unwrap();
        }
        headers.push((key, value));
    }

    (headers, length)
}

fn handle_connection(
    mut stream: TcpStream,
    record: &Mutex<Vec<Seen>>,
    replies: &[(u16, JsonValue)],
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }

    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
    let (headers, length) = read_headers(&mut reader);
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }

    let parsed = std::str::from_utf8(&body)
        .ok()
        .and_then(|s| ultron_json::parse(s).ok())
        .unwrap_or(JsonValue::Null);
    let index = {
        let mut seen = record.lock().unwrap();
        seen.push(Seen {
            path,
            headers,
            body: parsed,
        });
        seen.len() - 1
    };

    let (status, reply) = replies[index.min(replies.len() - 1)].clone();
    let reply = reply.to_string();
    let head = format!(
        concat!(
            "HTTP/1.1 {status} X\r\n",
            "content-type: application/json\r\n",
            "content-length: {len}\r\n",
            "connection: close\r\n\r\n"
        ),
        status = status,
        len = reply.len(),
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(reply.as_bytes());
}

/// Replies (status, JSON body) in order; past the end, the last one again.
fn fake(replies: Vec<(u16, JsonValue)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://127.0.0.1:{}/api/v1",
        listener.local_addr().unwrap().port()
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            handle_connection(stream, &record, &replies);
        }
    });

    (base, seen)
}

fn b64(bytes: &[u8]) -> String {
    ultron_encoding::base64::encode(bytes)
}

/// An OpenRouter images answer carrying `images` as (mime, bytes) data URLs, with optional text.
fn answer(images: &[(&str, &[u8])], text: Option<&str>) -> JsonValue {
    let images: Vec<JsonValue> = images
        .iter()
        .map(|(mime, bytes)| {
            let url = format!("data:{mime};base64,{}", b64(bytes));
            json!({"type": "image_url", "image_url": {"url": url}})
        })
        .collect();
    json!({
        "id": "gen-1",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": text,
                "images": images,
            }
        }],
    })
}

struct Setup {
    _dir: crate::common::TempDir,
    root: PathBuf,
    apis: KernelApis,
}

impl Setup {
    fn call(&self, kind: &str, payload: JsonValue) -> Result<JsonValue, String> {
        let payload: JsonMap = payload.as_object().cloned().unwrap();
        self.apis.handle(kind, payload, &Signal::new())
    }
}

fn setup(
    base_url: Option<String>,
    default_model: Option<&str>,
    key: Option<&str>,
) -> Setup {
    let dir = crate::common::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("cwd")).unwrap();
    let key = key.map(str::to_string);
    let module = ImagesModule::new(ImagesConfig {
        default_model: default_model.map(str::to_string),
        base_url,
        out_dir: root.join("out/images"),
        cwd: root.join("cwd"),
        api_key: Arc::new(move |provider: &str| {
            Ok(key.clone().filter(|_| provider == "openrouter"))
        }),
        transport: Arc::new(ai::ReqwestTransport::new(None)),
    });
    let inner =
        Arc::new(|kind: &str, _: JsonMap, _: &Signal| Err(format!("unhandled {kind}")));
    Setup {
        _dir: dir,
        root,
        apis: KernelApis::new(inner).with(Arc::new(module)),
    }
}

#[test]
fn images_generate_saves_image() {
    let (base, seen) = fake(vec![(
        200,
        answer(&[("image/png", b"PNG-BYTES")], Some("Here it is")),
    )]);
    let s = setup(Some(base), None, Some("or-key"));
    let result = s
        .call(
            "images.generate",
            json!({"prompt": "a red fox", "size": "16:9"}),
        )
        .unwrap();
    let path = s.root.join("out/images/image-1.png");
    assert_eq!(
        result,
        json!({"paths": [path.display().to_string()], "model": DEFAULT_IMAGE_MODEL})
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"PNG-BYTES");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/api/v1/chat/completions");
    assert_eq!(seen[0].header("authorization"), Some("Bearer or-key"));
    assert_eq!(
        seen[0].body,
        json!({
            "model": "google/gemini-2.5-flash-image",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "a red fox"}]}],
            "stream": false,
            "modalities": ["image", "text"],
            "image_config": {"aspect_ratio": "16:9"},
        })
    );
}

#[test]
fn images_n_and_out_naming() {
    let (base, seen) = fake(vec![
        (200, answer(&[("image/jpeg", b"one")], None)),
        (
            200,
            answer(&[("image/webp", b"two"), ("image/webp", b"three")], None),
        ),
    ]);
    // The `images.model` setting (an image-only model) and a resolution size; `out` relative to the cwd.
    let s = setup(Some(base), Some("openai/gpt-image-1"), Some("k"));
    let result = s
        .call(
            "images.generate",
            json!({"prompt": "logo", "n": 3, "size": "2K", "out": "art/logo"}),
        )
        .unwrap();
    let cwd = s.root.join("cwd");
    let paths =
        ["art/logo-1.jpg", "art/logo-2.webp", "art/logo-3.webp"].map(|p| cwd.join(p));
    let path_strings: Vec<String> = paths
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    assert_eq!(
        result,
        json!({"paths": path_strings, "model": "openrouter/openai/gpt-image-1"})
    );
    let contents: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_eq!(
        contents,
        [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "two requests gave three images");
    for request in seen.iter() {
        assert_eq!(
            request.body.at("model").as_str(),
            Some("openai/gpt-image-1")
        );
        assert_eq!(request.body.at("modalities"), &json!(["image"]));
        assert_eq!(
            request.body.at("image_config"),
            &json!({"image_size": "2K"})
        );
    }
    drop(seen);
    // An explicit model (bare catalog id) beats the setting; no size sends no image_config; a second call into the
    // default directory takes the next free numbers.
    let (base, seen) = fake(vec![(200, answer(&[("image/png", b"a")], None))]);
    let s2 = Setup {
        apis: KernelApis::new(Arc::new(|kind: &str, _: JsonMap, _: &Signal| {
            Err(format!("unhandled {kind}"))
        }))
        .with(Arc::new(ImagesModule::new(ImagesConfig {
            default_model: Some("openai/gpt-image-1".into()),
            base_url: Some(base),
            out_dir: s.root.join("out/images"),
            cwd,
            api_key: Arc::new(|_: &str| Ok(Some("k".into()))),
            transport: Arc::new(ai::ReqwestTransport::new(None)),
        }))),
        ..s
    };
    std::fs::create_dir_all(s2.root.join("out/images")).unwrap();
    std::fs::write(s2.root.join("out/images/image-1.png"), "taken").unwrap();
    let result = s2
        .call(
            "images.generate",
            json!({"prompt": "x", "model": "black-forest-labs/flux.2-pro"}),
        )
        .unwrap();
    assert_eq!(
        result.at("model").as_str(),
        Some("openrouter/black-forest-labs/flux.2-pro")
    );
    assert_eq!(
        result.at("paths"),
        &json!([s2.root.join("out/images/image-2.png").display().to_string()])
    );
    let body = seen.lock().unwrap()[0].body.clone();
    assert_eq!(
        body.at("model").as_str(),
        Some("black-forest-labs/flux.2-pro")
    );
    assert!(body.get("image_config").is_none(), "{body}");
}

#[test]
fn images_errors_write_nothing() {
    let (base, _) = fake(vec![(
        400,
        json!({"error": {"message": "Prompt rejected by moderation", "code": 400}}),
    )]);
    let s = setup(Some(base), None, Some("k"));
    let error = s
        .call("images.generate", json!({"prompt": "x"}))
        .unwrap_err();
    assert!(
        error.starts_with("Image generation failed: ")
            && error.contains("Prompt rejected by moderation"),
        "{error}"
    );
    assert!(!s.root.join("out").exists());

    let (base, _) = fake(vec![(200, answer(&[], Some("I cannot draw that")))]);
    let s = setup(Some(base), None, Some("k"));
    assert_eq!(
        s.call("images.generate", json!({"prompt": "x"}))
            .unwrap_err(),
        "Image generation failed: google/gemini-2.5-flash-image returned no image: I cannot draw that"
    );
    // n=2 where the second request fails: the first image is not written either.
    let (base, _) = fake(vec![
        (200, answer(&[("image/png", b"a")], None)),
        (200, answer(&[], None)),
    ]);
    let s = setup(Some(base), None, Some("k"));
    assert_eq!(
        s.call("images.generate", json!({"prompt": "x", "n": 2}))
            .unwrap_err(),
        "Image generation failed: google/gemini-2.5-flash-image returned no image"
    );
    assert!(!s.root.join("out").exists());

    // Refused before any request.
    let (base, seen) = fake(vec![(200, answer(&[("image/png", b"a")], None))]);
    let s = setup(Some(base.clone()), None, None);
    assert_eq!(
        s.call("images.generate", json!({"prompt": "x"}))
            .unwrap_err(),
        "No API key for openrouter image models: set OPENROUTER_API_KEY or log in with /login"
    );
    let s = setup(Some(base), None, Some("k"));
    let cases = [
        (
            json!({}),
            "images.generate prompt must be a non-empty string",
        ),
        (
            json!({"prompt": "  "}),
            "images.generate prompt must be a non-empty string",
        ),
        (
            json!({"prompt": "x", "n": 0}),
            "images.generate n must be an integer from 1 to 4",
        ),
        (
            json!({"prompt": "x", "n": 5}),
            "images.generate n must be an integer from 1 to 4",
        ),
        (
            json!({"prompt": "x", "n": 1.5}),
            "images.generate n must be an integer from 1 to 4",
        ),
        (
            json!({"prompt": "x", "model": 3}),
            "images.generate model must be a non-empty string",
        ),
        (
            json!({"prompt": "x", "model": "openai/gpt-4o"}),
            "Unknown image model: openai/gpt-4o (rlm.images.models() lists them)",
        ),
        (
            json!({"prompt": "x", "size": "1024x1024"}),
            "Unsupported image size: 1024x1024; use an aspect ratio such as \"16:9\" or one of 1K, 2K, 4K",
        ),
        (
            json!({"prompt": "x", "quality": "hd"}),
            "Unknown payload field: quality",
        ),
    ];
    for (payload, expected) in cases {
        assert_eq!(
            s.call("images.generate", payload.clone()).unwrap_err(),
            expected,
            "{payload}"
        );
    }
    assert_eq!(
        s.call("images.nope", json!({})).unwrap_err(),
        "Unknown images request: images.nope"
    );
    assert!(seen.lock().unwrap().is_empty(), "no request was sent");
}

#[test]
fn images_models_lists_catalog() {
    let s = setup(None, None, None);
    let models = s.call("images.models", json!({})).unwrap();
    let models = models.as_array().unwrap();
    let catalog: Vec<String> = ai::images::image_models("openrouter")
        .map(|m| format!("openrouter/{}", m.id))
        .collect();
    assert_eq!(
        models
            .iter()
            .map(|m| m.at("model").as_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        catalog
    );
    let expected_default = json!({
        "model": DEFAULT_IMAGE_MODEL,
        "name": "Google: Nano Banana (Gemini 2.5 Flash Image)",
    });
    assert!(models.contains(&expected_default));
}

/// How a call's model, size and `out` reach the request and the saved files: a `provider/id` model, a resolution and
/// an aspect ratio, the extension of every image type, and each way `out` names the files.
#[test]
fn images_models_sizes_and_out() {
    let image = |mime: &'static str| (mime, b"i".as_slice());
    let (base, seen) = fake(vec![
        (
            200,
            answer(
                &[
                    image("image/png"),
                    image("image/jpeg"),
                    image("image/webp"),
                    image("image/gif"),
                ],
                None,
            ),
        ),
        (
            200,
            answer(&[image("image/svg+xml"), image("image/x")], None),
        ),
        (200, answer(&[image("image/png")], None)),
        (200, answer(&[image("image/png")], None)),
        (200, answer(&[image("image/png"), image("image/png")], None)),
        (200, answer(&[image("image/gif")], None)),
    ]);
    let s = setup(Some(base), None, Some("k"));
    let cwd = s.root.join("cwd");
    std::fs::create_dir_all(cwd.join("art")).unwrap();
    let paths = |payload: JsonValue| {
        s.call("images.generate", payload)
            .unwrap()
            .at("paths")
            .clone()
    };
    let shown = |files: &[PathBuf]| {
        json!(
            files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
        )
    };
    let out = s.root.join("out/images");
    assert_eq!(
        paths(
            json!({"prompt": "x", "model": "openrouter/openai/gpt-image-1", "size": "4K", "n": 4})
        ),
        shown(
            &["image-1.png", "image-2.jpg", "image-3.webp", "image-4.gif"]
                .map(|f| out.join(f))
        )
    );
    assert_eq!(
        paths(json!({"prompt": "x", "size": "21:9", "n": 2, "out": "pics"})),
        shown(&[cwd.join("pics-1.svg"), cwd.join("pics-2.img")])
    );
    assert_eq!(
        paths(json!({"prompt": "x", "out": "cat.jpeg"})),
        shown(&[cwd.join("cat.jpeg")])
    );
    assert_eq!(
        paths(json!({"prompt": "x", "out": "cat"})),
        shown(&[cwd.join("cat.png")])
    );
    assert_eq!(
        paths(json!({"prompt": "x", "n": 2, "out": "dog.jpeg"})),
        shown(&[cwd.join("dog-1.jpeg"), cwd.join("dog-2.jpeg")])
    );
    assert_eq!(
        paths(json!({"prompt": "x", "out": "art"})),
        shown(&[cwd.join("art/image-1.gif")])
    );
    let bodies: Vec<JsonValue> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.body.clone())
        .collect();
    assert_eq!(bodies[0].at("model").as_str(), Some("openai/gpt-image-1"));
    assert_eq!(bodies[0].at("image_config"), &json!({"image_size": "4K"}));
    assert_eq!(
        bodies[1].at("image_config"),
        &json!({"aspect_ratio": "21:9"})
    );
    assert!(
        s.call(
            "images.generate",
            json!({"prompt": "x", "model": "openrouter/"})
        )
        .is_err()
    );
    for bad in ["4k", "16:", ":9", "0:1", "16:9:1", "a:b", "3K"] {
        assert_eq!(
            s.call("images.generate", json!({"prompt": "x", "size": bad}))
                .unwrap_err(),
            format!(
                "Unsupported image size: {bad}; use an aspect ratio such as \"16:9\" or one of 1K, 2K, 4K"
            )
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 6, "refused calls send nothing");
}
