use roam_core::wire::{
    BoundEntry, BoundMember, ChordFrame, ChordMessage, WireCodecError, WirePart, decode_frame, decode_hex,
    encode_frame, encode_hex, parse_bridge_message,
};
use roam_core::{FrameLimits, validate_raw_frame};
use serde_json::{Value, json};
use std::io::{self, Read};
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let Some(cmd) = args.get(1).map(String::as_str) else {
        print_usage();
        return ExitCode::from(2);
    };
    let result = match cmd {
        "decode-hex" => run_decode_hex(args.get(2).map(String::as_str)),
        "encode-json" => run_encode_json(args.get(2).map(String::as_str)),
        "validate-envelope" => run_validate_envelope(args.get(2).map(String::as_str)),
        "validate-bridge" => run_validate_bridge(args.get(2).map(String::as_str)),
        "bench-4k" => run_bench_4k(args.get(2).map(String::as_str)),
        _ => {
            print_usage();
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            let payload = serde_json::to_string(&json!({ "ok": false, "error": err }))
                .unwrap_or_else(|_| "{\"ok\":false}".to_owned());
            eprintln!("{payload}");
            ExitCode::from(1)
        }
    }
}

fn print_usage() {
    eprintln!("usage: roam-wire-codec <decode-hex|encode-json|validate-envelope|validate-bridge|bench-4k> [input]");
}

fn read_input(arg: Option<&str>) -> Result<String, WireCodecError> {
    if let Some(value) = arg {
        return Ok(value.to_owned());
    }
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|err| WireCodecError::invalid_args("io_error", format!("stdin read failed: {err}")))?;
    Ok(buf)
}

fn run_decode_hex(arg: Option<&str>) -> Result<String, WireCodecError> {
    let hex_input = read_input(arg)?;
    let bytes = decode_hex(&hex_input)?;
    let frame = decode_frame(&bytes)?;
    let roundtrip = encode_frame(&frame)?;
    let out = json!({
        "ok": true,
        "byte_length": bytes.len(),
        "roundtrip_exact": roundtrip == bytes,
        "hex": encode_hex(&roundtrip),
        "frame": frame,
    });
    serde_json::to_string(&out)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("serialize failed: {err}")))
}

fn run_encode_json(arg: Option<&str>) -> Result<String, WireCodecError> {
    let raw = read_input(arg)?;
    let frame: ChordFrame = serde_json::from_str(&raw)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("invalid ChordFrame JSON: {err}")))?;
    let bytes = encode_frame(&frame)?;
    let out = json!({
        "ok": true,
        "byte_length": bytes.len(),
        "hex": encode_hex(&bytes),
    });
    serde_json::to_string(&out)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("serialize failed: {err}")))
}

fn run_validate_envelope(arg: Option<&str>) -> Result<String, WireCodecError> {
    let raw = read_input(arg)?;
    let validated = validate_raw_frame(raw.as_bytes(), FrameLimits::default())
        .map_err(|err| WireCodecError::invalid_args("invalid_envelope", err.to_string()))?;
    let env = validated.envelope();
    let out = json!({
        "ok": true,
        "tag": env.tag,
        "version": env.version,
        "envelope": env,
    });
    serde_json::to_string(&out)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("serialize failed: {err}")))
}

fn run_validate_bridge(arg: Option<&str>) -> Result<String, WireCodecError> {
    let raw = read_input(arg)?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("invalid JSON: {err}")))?;
    let parsed = parse_bridge_message(&value)?;
    let out = json!({
        "ok": true,
        "message": parsed,
    });
    serde_json::to_string(&out)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("serialize failed: {err}")))
}

fn run_bench_4k(arg: Option<&str>) -> Result<String, WireCodecError> {
    let iterations: usize = match arg {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| WireCodecError::invalid_args("invalid_args", "iterations must be a positive integer"))?,
        None => 10_000,
    };
    if iterations == 0 {
        return Err(WireCodecError::invalid_args("invalid_args", "iterations must be >= 1"));
    }
    let frame = build_4k_frame();
    let encoded_once = encode_frame(&frame)?;
    let mut samples_ns = Vec::with_capacity(iterations);
    let total_start = Instant::now();
    for _ in 0..iterations {
        let t0 = Instant::now();
        let bytes = encode_frame(&frame)?;
        let decoded = decode_frame(&bytes)?;
        std::hint::black_box(&decoded);
        samples_ns.push(t0.elapsed().as_nanos() as u64);
    }
    let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
    samples_ns.sort_unstable();
    let p50_ms = percentile_ns(&samples_ns, 50) as f64 / 1_000_000.0;
    let p95_ms = percentile_ns(&samples_ns, 95) as f64 / 1_000_000.0;
    let p99_ms = percentile_ns(&samples_ns, 99) as f64 / 1_000_000.0;
    let out = json!({
        "ok": true,
        "iterations": iterations,
        "frame_bytes": encoded_once.len(),
        "total_ms": total_ms,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "p99_ms": p99_ms,
    });
    serde_json::to_string(&out)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("serialize failed: {err}")))
}

fn build_4k_frame() -> ChordFrame {
    let mut payload = String::from("{\"doc\":\"roam-bench-4k\",\"body\":\"");
    while payload.len() < 4060 {
        payload.push_str("0123456789abcdef");
    }
    payload.truncate(4060);
    payload.push_str("\"}");
    ChordFrame::new(ChordMessage::Bound {
        holds: vec![BoundEntry {
            hold: 1,
            granted: vec![0, 1],
            members: vec![BoundMember {
                member: 0,
                value: WirePart::Plain(payload.into_bytes()),
            }],
            failed: Vec::new(),
            follows: Some(1),
        }],
    })
}

fn percentile_ns(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) * pct) / 100;
    sorted[idx]
}
