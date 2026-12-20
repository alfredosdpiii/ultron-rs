//! Seeded property tests for YAML frontmatter parsing and prompt template argument splitting.

use resources::frontmatter;
use resources::prompt_templates::{PromptTemplate, expand_prompt_template, parse_command_args};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

#[test]
fn pbt_frontmatter_and_templates() {
    const TOKENS: &[&str] = &[
        "---",
        "\n",
        "\r\n",
        "\u{feff}",
        "name: ",
        "desc: ",
        "\"quoted\"",
        "'single'",
        "[unclosed",
        ": : :",
        "café",
        "日本語",
        "🔥",
        "body line",
        "  indented: true",
    ];
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let mut doc = String::new();
        for _ in 0..(1 + rng.below(18)) {
            doc.push_str(rng.pick(TOKENS));
        }
        if let Ok(parsed) = frontmatter::parse(&doc) {
            let _ = frontmatter::to_json(&parsed.frontmatter);
            assert_eq!(frontmatter::strip(&doc).unwrap(), parsed.body);
        }

        let valid_body = format!("Hello body {seed} 日本語");
        let valid_doc = format!(
            "\u{feff}---\r\nname: tpl-{seed}\r\ndescription: ok\r\n---\r\n{valid_body}"
        );
        let ok = frontmatter::parse(&valid_doc).unwrap();
        assert_eq!(
            frontmatter::string_field(&ok.frontmatter, "name"),
            Some(format!("tpl-{seed}").as_str())
        );
        assert_eq!(ok.body, valid_body);

        let invalid_doc = format!("---\nkey: [unclosed {seed}\n---\nbody");
        assert!(
            frontmatter::parse(&invalid_doc).is_err(),
            "seed {seed}: invalid YAML frontmatter accepted"
        );

        let args = format!("alpha \"two words {seed}\" 'three words' tail");
        let split = parse_command_args(&args);
        assert_eq!(split.len(), 4, "seed {seed}: {split:?}");

        let templates = vec![PromptTemplate {
            name: "greet".into(),
            description: "d".into(),
            argument_hint: None,
            content: "Hi $1 and $@".into(),
            scope: "project",
            file_path: "greet.md".into(),
        }];
        let expanded = expand_prompt_template(&format!("/greet world-{seed} extra"), &templates);
        assert!(expanded.contains(&format!("world-{seed}")));
    }
}
