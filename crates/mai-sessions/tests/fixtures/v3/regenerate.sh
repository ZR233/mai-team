#!/usr/bin/env bash
# 在显式 scratch 内还原固定基线写端，生成真实旧 SDK 夹具；不写 Git、不覆盖任何目录。
set -euo pipefail
workspace="$(git rev-parse --show-toplevel)"
source_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
scratch="${1:?请传入不存在的隔离 scratch 目录}"
test ! -e "$scratch"
mkdir "$scratch"
scratch="$(cd "$scratch" && pwd)"
base=6eb605494bfc6e195eb2210969686965e3f998b4
while IFS= read -r file; do
    relative="${file#crates/mai-sessions/}"
    mkdir -p "$scratch/$(dirname "$relative")"
    git -C "$workspace" show "$base:$file" > "$scratch/$relative"
done < <(git -C "$workspace" ls-tree -r --name-only "$base" crates/mai-sessions/src)
cat > "$scratch/Cargo.toml" <<'MANIFEST'
[workspace]
[package]
name="legacy-mai-sessions"
version="0.0.0"
edition="2024"
[lib]
name="mai_sessions"
[dependencies]
MANIFEST
git -C "$workspace" show "$base:Cargo.toml" |
    grep -E '^(any-agent|futures|rusqlite|serde|serde_json|tempfile|thiserror|tokio|tokio-util|tracing|uuid|pretty_assertions) = ' >> "$scratch/Cargo.toml"
git -C "$workspace" show "$base:Cargo.lock" > "$scratch/Cargo.lock"
mkdir -p "$scratch/src/bin"
cp "$source_dir/generate.rs" "$scratch/src/bin/generate.rs"
cargo run --manifest-path "$scratch/Cargo.toml" --offline --target-dir "$workspace/target" --bin generate -- "$scratch/fixture-v3"
