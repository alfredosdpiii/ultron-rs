//! Tests for clipboard copy routing, OSC 52, clipboard image reading/conversion,
//! and the background ClipboardService thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tui_input::{
    Clipboard, ClipboardImage, ClipboardRead, ClipboardReply, ClipboardService, CopyEnv, CopyIo,
    ImageRead, ImageSources, convert_to_png, copy_to_clipboard, extension_for_image_mime_type,
    is_wayland_session, is_wsl, osc52, powershell_script, preferred_image_type,
    read_clipboard_image, rgba_to_png,
};

#[derive(Default)]
struct MockIo {
    calls: Vec<(String, Vec<String>, Option<String>)>,
    native: Option<bool>,
    native_calls: usize,
    fail: Vec<&'static str>,
    wslpath: Option<&'static str>,
    temp: Vec<(PathBuf, String)>,
    removed: Vec<PathBuf>,
}

impl CopyIo for MockIo {
    fn native_set_text(&mut self, _text: &str) -> Option<Result<(), String>> {
        self.native_calls += 1;
        self.native.map(|ok| {
            if ok {
                Ok(())
            } else {
                Err("native failed".into())
            }
        })
    }

    fn run(
        &mut self,
        command: &str,
        args: &[String],
        input: Option<&str>,
        _timeout_ms: u64,
    ) -> Option<Vec<u8>> {
        self.calls
            .push((command.into(), args.to_vec(), input.map(str::to_string)));
        if self.fail.contains(&command) {
            return None;
        }
        if command == "wslpath" {
            return Some(self.wslpath.unwrap_or("").as_bytes().to_vec());
        }
        Some(Vec::new())
    }

    fn write_temp(&mut self, text: &str) -> Result<PathBuf, String> {
        let path = PathBuf::from(format!("/virtual/pi-wsl-clip-{}.txt", self.temp.len()));
        self.temp.push((path.clone(), text.into()));
        Ok(path)
    }

    fn remove(&mut self, path: &Path) {
        self.removed.push(path.to_path_buf());
    }
}

impl MockIo {
    fn names(&self) -> Vec<&str> {
        self.calls.iter().map(|(cmd, _, _)| cmd.as_str()).collect()
    }
}

fn run_copy(
    platform: &str,
    vars: &[(&str, &str)],
    io: &mut MockIo,
    text: &str,
) -> Result<Option<String>, String> {
    let owned: Vec<(String, String)> = vars
        .iter()
        .map(|(key, val)| ((*key).to_string(), (*val).to_string()))
        .collect();
    let var = move |name: &str| {
        owned
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, val)| val.clone())
    };
    let env = CopyEnv {
        platform,
        var: &var,
        proc_version: Some("Linux version 6.9 (gcc)".into()),
    };
    copy_to_clipboard(text, &env, io)
}

#[test]
fn copy_linux_cli_and_fallback_order() {
    let mut io = MockIo {
        fail: vec!["wl-copy", "xclip"],
        ..MockIo::default()
    };
    let vars = [("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")];
    assert_eq!(run_copy("linux", &vars, &mut io, "hello"), Ok(None));
    assert_eq!(io.names(), ["wl-copy", "xclip", "xsel"]);

    let mut failed = MockIo {
        fail: vec!["xclip", "xsel"],
        ..MockIo::default()
    };
    assert_eq!(
        run_copy("linux", &[("DISPLAY", ":0")], &mut failed, "hello"),
        Err("Clipboard unavailable: install `xclip` or `xsel`, or check X11 access".into())
    );
}

#[test]
fn copy_headless_and_remote_osc52() {
    let mut io = MockIo::default();
    assert_eq!(
        run_copy("linux", &[], &mut io, "hello"),
        Ok(Some("\x1b]52;c;aGVsbG8=\x07".into()))
    );
    assert!(io.calls.is_empty());

    let mut remote = MockIo {
        native: Some(true),
        ..MockIo::default()
    };
    assert_eq!(
        run_copy("darwin", &[("SSH_CONNECTION", "a b")], &mut remote, "hello"),
        Ok(Some("\x1b]52;c;aGVsbG8=\x07".into()))
    );

    assert_eq!(osc52(&"x".repeat(80_000)), None);
}

#[test]
fn copy_wsl_powershell_and_wt_osc52() {
    let mut io = MockIo {
        wslpath: Some("C:\\clip.txt\n"),
        ..MockIo::default()
    };
    assert_eq!(
        run_copy("linux", &[("WSL_DISTRO_NAME", "Ubuntu")], &mut io, "hi"),
        Ok(None)
    );
    assert_eq!(io.names(), ["wslpath", "powershell.exe"]);
    assert_eq!(io.removed, [io.temp[0].0.clone()]);

    let mut wt_io = MockIo::default();
    let wt_vars = [("WSL_DISTRO_NAME", "Ubuntu"), ("WT_SESSION", "1")];
    assert_eq!(
        run_copy("linux", &wt_vars, &mut wt_io, "hello"),
        Ok(Some("\x1b]52;c;aGVsbG8=\x07".into()))
    );
    assert!(wt_io.calls.is_empty());
}

#[test]
fn copy_proc_needs_injected_path() {
    let timeout = Some(Duration::from_secs(1));
    assert_eq!(tui_input::proc::run::<&str>("sh", None, &[], None, timeout), None);
}

#[test]
fn clipboard_image_helpers_and_png() {
    let env_wl = |key: &str| (key == "XDG_SESSION_TYPE").then(|| "wayland".into());
    assert!(is_wayland_session(&env_wl));
    let env_empty = |_: &str| None;
    assert!(is_wsl(&env_empty, Some("Linux 5.15-microsoft-WSL2")));
    assert!(!is_wsl(&env_empty, Some("Linux 6.9")));

    assert_eq!(extension_for_image_mime_type("IMAGE/JPEG; q=1"), Some("jpg"));
    assert_eq!(extension_for_image_mime_type("image/png"), Some("png"));
    assert_eq!(extension_for_image_mime_type("image/bmp"), None);

    let types = vec!["text/plain".into(), "image/webp".into(), "image/png".into()];
    assert_eq!(preferred_image_type(&types).as_deref(), Some("image/png"));

    let png = rgba_to_png(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(rgba_to_png(0, 1, Vec::new()), None);

    let script = powershell_script("C:\\it's\\clip.png");
    assert!(script.contains("$path = 'C:\\it''s\\clip.png'"));
}

#[test]
fn convert_bmp_to_png() {
    // Minimal 1x1 24-bit bottom-up BMP (54-byte header + 4-byte padded row).
    let mut bmp = vec![0u8; 58];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&(58u32).to_le_bytes());
    bmp[10..14].copy_from_slice(&(54u32).to_le_bytes());
    bmp[14..18].copy_from_slice(&(40u32).to_le_bytes());
    bmp[18..22].copy_from_slice(&(1i32).to_le_bytes());
    bmp[22..26].copy_from_slice(&(1i32).to_le_bytes());
    bmp[26..28].copy_from_slice(&(1u16).to_le_bytes());
    bmp[28..30].copy_from_slice(&(24u16).to_le_bytes());
    bmp[54..57].copy_from_slice(&[0x10, 0x20, 0x30]);

    let png = convert_to_png(&bmp).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(convert_to_png(b"not an image"), None);
}

#[test]
fn read_clipboard_image_wayland_flow() {
    let mut run = |program: &str, args: &[&str]| -> Option<Vec<u8>> {
        match (program, args) {
            ("wl-paste", ["--list-types"]) => Some(b"text/plain\nimage/png\n".to_vec()),
            ("wl-paste", ["--type", "image/png", "--no-newline"]) => {
                Some(b"\x89PNG\r\n\x1a\ndata".to_vec())
            }
            _ => None,
        }
    };
    let var = |key: &str| (key == "WAYLAND_DISPLAY").then(|| "wayland-1".into());
    let mut native = || ImageRead::Failed;
    let temp_file = || PathBuf::from("/unused");
    let got = read_clipboard_image(ImageSources {
        platform: "linux",
        var: &var,
        proc_version: None,
        run: &mut run,
        native: &mut native,
        temp_file: &temp_file,
    });
    assert_eq!(
        got,
        ImageRead::Image {
            bytes: b"\x89PNG\r\n\x1a\ndata".to_vec(),
            mime_type: "image/png".into(),
        }
    );
}

struct FakeClipboard {
    text: String,
    image: Option<ClipboardImage>,
}

impl Clipboard for FakeClipboard {
    fn get_text(&mut self) -> Result<String, String> {
        Ok(self.text.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.text = text.to_string();
        Ok(())
    }

    fn get_image(&mut self) -> Result<ClipboardImage, String> {
        self.image
            .clone()
            .ok_or_else(|| "no image".to_string())
    }
}

fn recv_reply(service: &ClipboardService) -> ClipboardReply {
    service
        .replies()
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
}

#[test]
fn clipboard_service_roundtrip() {
    let board = FakeClipboard {
        text: "initial".into(),
        image: Some(ClipboardImage {
            bytes: vec![1, 2, 3],
            mime_type: "image/png".into(),
        }),
    };
    let service = ClipboardService::spawn(board).unwrap();

    service.copy("updated");
    service.request(ClipboardRead::Text);
    assert_eq!(recv_reply(&service), ClipboardReply::Text("updated".into()));

    service.request(ClipboardRead::Image);
    assert_eq!(
        recv_reply(&service),
        ClipboardReply::Image {
            data: ultron_encoding::base64::encode([1, 2, 3]),
            mime_type: "image/png".into(),
        }
    );

    service.copy_checked("checked");
    assert_eq!(recv_reply(&service), ClipboardReply::Copied(Ok(None)));

    let mut yank = service.yank_sink();
    yank("yanked");
    service.request(ClipboardRead::Text);
    assert_eq!(recv_reply(&service), ClipboardReply::Text("yanked".into()));

    service.shutdown();
}
