#!/usr/bin/env bash
# 在隔离依赖图中验证真实产品存储和迁移模块，不加载在线运行时或生成产品 Cargo.lock。
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CHECK_DIR="$(mktemp -d)"
trap 'rm -rf "$CHECK_DIR"' EXIT
mkdir -p "$CHECK_DIR/check/src" "$CHECK_DIR/crates/mai-store" "$CHECK_DIR/crates/mai-protocol"
cat > "$CHECK_DIR/Cargo.toml" <<EOF
[workspace]
members = ["check", "crates/mai-store", "crates/mai-protocol"]
resolver = "3"
EOF
# 仅复制依赖声明；真实源码通过链接参与编译，不复制或改动产品工作区。
awk '
  FNR == NR {
    if ($0 ~ /\.workspace *= *true/) {
      split($0, fields, /[.]/)
      needed[fields[1]] = 1
    }
    next
  }
  /^\[workspace.package\]/ { section = "package"; print; next }
  /^\[workspace.dependencies\]/ { section = "dependencies"; print; next }
  section == "package" && ($1 == "edition" || $1 == "license") { print }
  section == "dependencies" && ($1 in needed) { print }
' <(cat "$ROOT_DIR/crates/mai-store/Cargo.toml" "$ROOT_DIR/crates/mai-protocol/Cargo.toml") \
  "$ROOT_DIR/Cargo.toml" >> "$CHECK_DIR/Cargo.toml"
for crate in mai-store mai-protocol; do
  cp "$ROOT_DIR/crates/$crate/Cargo.toml" "$CHECK_DIR/crates/$crate/Cargo.toml"
  ln -s "$ROOT_DIR/crates/$crate/src" "$CHECK_DIR/crates/$crate/src"
  if [[ -d "$ROOT_DIR/crates/$crate/tests" ]]; then
    ln -s "$ROOT_DIR/crates/$crate/tests" "$CHECK_DIR/crates/$crate/tests"
  fi
done
cat > "$CHECK_DIR/check/Cargo.toml" <<EOF
[package]
name = "mai-offline-migration-check"
version = "0.0.0"
edition = "2024"
[dependencies]
mai-store = { path = "../crates/mai-store" }
anyhow = "1"
clap = { version = "4", features = ["derive"] }
rusqlite = { version = "0.39", features = ["backup", "bundled"] }
rustix = { version = "1", features = ["fs"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
sha2 = "0.10"
toml = "1"
uuid = { version = "1", features = ["v4"] }
[dev-dependencies]
pretty_assertions = "1"
tempfile = "3"
tokio = { version = "1", features = ["full"] }
EOF
cat > "$CHECK_DIR/check/src/lib.rs" <<EOF
pub mod maintenance {
    #[path = "$ROOT_DIR/crates/mai-server/src/maintenance/archive_files.rs"]
    mod archive_files;
    #[path = "$ROOT_DIR/crates/mai-server/src/maintenance/archive_sqlite.rs"]
    mod archive_sqlite;
    #[path = "$ROOT_DIR/crates/mai-server/src/maintenance/data_directory.rs"]
    mod data_directory;
    pub use data_directory::DataDirectoryLease;
    #[path = "$ROOT_DIR/crates/mai-server/src/maintenance/any_agent.rs"]
    pub mod any_agent;
}
EOF
cargo test --manifest-path "$CHECK_DIR/Cargo.toml" -p mai-offline-migration-check --lib
cargo test --manifest-path "$CHECK_DIR/Cargo.toml" -p mai-store --lib
