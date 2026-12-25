//! The container build.

use sirius_testkit::files::lf;

/// The text after `header` up to the next stage.
fn dockerfile_stage<'a>(dockerfile: &'a str, header: &str) -> &'a str {
    let start = dockerfile
        .find(&format!("{header}\n"))
        .unwrap_or_else(|| panic!("missing stage {header}"));
    let body = &dockerfile[start + header.len()..];
    body.find("\nFROM ").map_or(body, |end| &body[..end])
}

#[test]
fn dockerfile_caches_dependencies_before_sources() {
    let dockerfile = &lf(include_str!("../Dockerfile"));
    assert!(!dockerfile.contains("COPY . ."));
    // The builder follows the newest compiler. The oldest supported one has a CI job of its own.
    let numbers = |version: &str| -> Vec<u32> {
        let numbers = version.split('.').map(|number| number.parse().unwrap());
        numbers.collect()
    };
    let compiler = (dockerfile.lines())
        .find_map(|line| {
            line.strip_prefix("FROM rust:")?
                .strip_suffix("-alpine AS chef")
        })
        .expect("the first stage uses the official Rust image");
    let manifest: toml_edit::DocumentMut = include_str!("../Cargo.toml").parse().unwrap();
    let oldest = manifest["workspace"]["package"]["rust-version"].as_str();
    assert!(numbers(compiler) >= numbers(oldest.unwrap()), "{compiler}");
    let chef = dockerfile_stage(dockerfile, &format!("FROM rust:{compiler}-alpine AS chef"));
    assert!(chef.contains("cargo install cargo-chef --version 0.1.78 --locked"));
    let planner = dockerfile_stage(dockerfile, "FROM chef AS planner");
    // Without the crates cargo cannot even read the workspace, and the recipe misses the build
    // script of sirius-protocol, so cook skips its build-dependencies.
    for input in [
        "COPY Cargo.toml Cargo.lock ./",
        "COPY crates ./crates",
        "COPY src ./src",
    ] {
        assert!(planner.contains(input), "{input}");
    }
    assert!(planner.contains("cargo chef prepare --recipe-path recipe.json"));
    let builder = dockerfile_stage(dockerfile, "FROM chef AS builder");
    let at = |needle: &str| {
        builder
            .find(needle)
            .unwrap_or_else(|| panic!("builder lacks {needle}"))
    };
    // Without the package both would also build crates and features that the program does not use.
    let cook = at(
        "RUN cargo chef cook --release --locked --recipe-path recipe.json -p sirius-api-proxy\n",
    );
    let build = at("RUN cargo build --release --locked -p sirius-api-proxy\n");
    for input in [
        "COPY Cargo.toml Cargo.lock ./",
        "COPY crates ./crates",
        "COPY src ./src",
        "COPY protocol ./protocol",
        "COPY LICENSE* ./",
    ] {
        assert!(cook < at(input) && at(input) < build, "{input}");
    }
    // VERSION stays out of the cooked layer and is still checked before the real build.
    let version = at("ARG VERSION=dev");
    let check = at("grep -Fx \"version = \\\"${VERSION#v}\\\"\" Cargo.toml");
    assert!(cook < version && version < check && check < build);
    // Builds name this stage to install its packages again instead of using a cached layer.
    let alpine = (dockerfile.lines())
        .find(|line| line.starts_with("FROM alpine:") && line.ends_with(" AS runtime"))
        .expect("the last stage uses the official Alpine image");
    let runtime = dockerfile_stage(dockerfile, alpine);
    for line in [
        "RUN apk add --no-cache ca-certificates tzdata git openssh-keygen",
        "COPY --from=builder /app/LICENSE* /usr/share/licenses/sirius-api-proxy/",
        "COPY --from=builder /app/target/release/sirius-api-proxy /usr/local/bin/sirius-api-proxy",
        "COPY --from=builder /app/protocol /app/protocol",
        "USER sirius",
    ] {
        assert!(runtime.contains(line), "{line}");
    }
    // The context is a whitelist, so local configuration and secrets never reach the builder.
    let ignore = lf(include_str!("../.dockerignore"));
    let entries: Vec<&str> = ignore.lines().collect();
    assert_eq!(entries.first(), Some(&"**"));
    for input in [
        "!Cargo.toml",
        "!Cargo.lock",
        "!crates/**",
        "!src/**",
        "!protocol/**",
        "!LICENSE*",
    ] {
        assert!(entries.contains(&input), "{input}");
    }
}
