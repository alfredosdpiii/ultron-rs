//! Integration tests for `ultron-knowledge` compiled into one test binary.

mod common;

#[path = "graph.rs"]
mod graph;
#[path = "relations.rs"]
mod relations;
#[path = "similar.rs"]
mod similar;
