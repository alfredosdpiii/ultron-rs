//! External analyzers probed by `ultron setup` and the bundled Loki version.

pub struct Analyzer {
    pub name: &'static str,
    pub language: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub install_hint: &'static str,
}

pub const ANALYZERS: [Analyzer; 8] = [
    Analyzer {
        name: "ruff",
        language: "Python",
        command: "ruff",
        args: &["--version"],
        install_hint: "uv tool install ruff (or pipx install ruff)",
    },
    Analyzer {
        name: "ty",
        language: "Python types",
        command: "ty",
        args: &["--version"],
        install_hint: "uv tool install ty (or mypy / pyright)",
    },
    Analyzer {
        name: "tsc",
        language: "TypeScript types",
        command: "tsc",
        args: &["--version"],
        install_hint: "npm i -D typescript in the project (node_modules/.bin/tsc is used when present)",
    },
    Analyzer {
        name: "oxlint",
        language: "JavaScript/TypeScript",
        command: "oxlint",
        args: &["--version"],
        install_hint: concat!(
            "npm i -D oxlint @oxlint/plugins in the project ",
            "(node_modules/.bin/oxlint is used when present)"
        ),
    },
    Analyzer {
        name: "golangci-lint",
        language: "Go",
        command: "golangci-lint",
        args: &["--version"],
        install_hint: "https://golangci-lint.run/welcome/install/",
    },
    Analyzer {
        name: "clippy",
        language: "Rust",
        command: "cargo",
        args: &["clippy", "--version"],
        install_hint: "rustup component add clippy",
    },
    Analyzer {
        name: "credo",
        language: "Elixir",
        command: "mix",
        args: &["--version"],
        install_hint: concat!(
            "install Elixir, then add {:credo, only: [:dev, :test]} ",
            "to the project's mix.exs deps"
        ),
    },
    Analyzer {
        name: "sobelow",
        language: "Phoenix security",
        command: "mix",
        args: &["--version"],
        install_hint: concat!(
            "install Elixir, then add {:sobelow, only: [:dev, :test]} ",
            "to the project's mix.exs deps"
        ),
    },
];

pub fn bundled_version() -> String {
    crate::VERSION.to_string()
}
