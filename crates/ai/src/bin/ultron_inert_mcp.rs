//! `ultron-inert-mcp <manifest>`: standalone inert MCP inventory server for
//! `claude-subscription` provider process tests (`ultron __internal inert-mcp` in the product).

#![forbid(unsafe_code)]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = ai::claude_subscription::inert_mcp::run(&args) {
        eprintln!("{message}");
        std::process::exit(1);
    }
}
