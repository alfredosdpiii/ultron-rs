ARG STITCH_BASE
FROM ${STITCH_BASE}
COPY --from=source . /src
RUN for f in /src/crates/*/src/lib.rs; do \
      sed -i '1i #![feature(result_option_map_or_default, round_char_boundary, duration_constructors_lite)]' "$f"; \
    done && \
    mkdir -p /src/crates/diagram/src/diagram && \
    cp /src/crates/session-core/src/diagram/contrast.rs /src/crates/session-core/src/diagram/svg.rs /src/crates/diagram/src/diagram/ && \
    printf '[package]\nname = "ultron-diagram"\nversion = "1.0.2"\nedition = "2024"\n[lib]\nname = "diagram"\n[dependencies]\nresvg = { version = "=0.48.1", default-features = false, features = ["text", "system-fonts"] }\ntheme = { package = "ultron-theme", path = "../theme", version = "=1.0.2" }\n' > /src/crates/diagram/Cargo.toml && \
    printf '#![feature(result_option_map_or_default, round_char_boundary)]\npub mod diagram { pub mod contrast; pub mod svg; }\npub use diagram::{contrast, svg};\n' > /src/crates/diagram/src/lib.rs
