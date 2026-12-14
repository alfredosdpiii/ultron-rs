//! Seeded property tests for CLI argument parsing, --mode validation, session name normalization,
//! and HTML export script-escaping safety.

use cli::args::{normalize_session_name, parse_args};
use cli::export_html::{generate_html, native_entries_data};
use serde_json::json;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

#[test]
fn pbt_cli_args_and_html_export() {
    const FLAGS: &[&str] = &[
        "--print",
        "-p",
        "--continue",
        "-c",
        "--no-session",
        "--mode",
        "json",
        "text",
        "rpc",
        "bogus-mode",
        "--model",
        "claude-sonnet-4-5",
        "--thinking",
        "high",
        "invalid-level",
        "--session-name",
        "  my session  ",
        "--help",
        "--version",
        "@file.txt",
        "prompt 日本語 🔥",
        "--unknown-flag",
        "--",
    ];

    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let argc = rng.below(10);
        let argv: Vec<String> = (0..argc).map(|_| (*rng.pick(FLAGS)).to_string()).collect();
        let parsed = parse_args(&argv);
        let _ = parsed.to_json();

        let bad_mode = vec!["--mode".to_string(), format!("invalid_{seed}")];
        let bad_parsed = parse_args(&bad_mode);
        assert!(
            !bad_parsed.diagnostics.is_empty(),
            "seed {seed}: invalid --mode produced no diagnostic"
        );

        let raw_name = format!("  name-{seed} \t\n ");
        let norm = normalize_session_name(&raw_name);
        if let Some(n) = &norm {
            assert_eq!(normalize_session_name(n).as_deref(), Some(n.as_str()));
        }
    }

    for seed in 0..80_u64 {
        let payload = format!("</script><img src=x onerror=alert({seed})> & \"quotes\" 日本語 🔥");
        let entries = vec![json!({
            "type": "message",
            "id": format!("e{seed}"),
            "parentId": null,
            "timestamp": "2026-12-01T00:00:00Z",
            "message": {"role": "user", "content": payload, "timestamp": 1}
        })];
        let data = native_entries_data(&format!("s-{seed}"), "/work", 1.0, &entries);
        let html = generate_html(&data, None);
        assert!(html.contains("<!DOCTYPE html") || html.contains("<html"));
        assert!(
            !html.contains(&format!("onerror=alert({seed})>")),
            "seed {seed}: unescaped HTML payload leaked into export"
        );
    }
}
