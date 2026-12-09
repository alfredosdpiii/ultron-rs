//! Prints resident memory around opening a memory-log store and running one search: `rss_probe <root> <query>`.

use std::time::Instant;

use memory_log::MemoryStore;

fn status(stage: &str) {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| {
        text.lines()
            .find(|line| line.starts_with(name))
            .map_or("?", |line| line[name.len()..].trim())
            .to_string()
    };
    println!(
        "{stage:<14} VmRSS {:>12}  VmHWM {:>12}",
        field("VmRSS:"),
        field("VmHWM:")
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args.next().ok_or("usage: rss_probe <root> <query>")?;
    let query = args.next().unwrap_or_else(|| "memory index".to_string());
    status("before open");
    let started = Instant::now();
    let mut store = MemoryStore::open_lazy(&root)?;
    store.ensure_indexed()?;
    let opened = started.elapsed();
    status("after open");
    let hits = store.sessions_search(&query, None, 10);
    let total = started.elapsed();
    status("after search");
    println!("hits {}  open {opened:?}  open+search {total:?}", hits.len());
    for hit in &hits {
        println!("hit {} {} {:.6}", hit.session_id, hit.seq, hit.score);
    }
    Ok(())
}
