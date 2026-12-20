#!/usr/bin/env bash
set -euo pipefail

example_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

# The directory to place the web page in.
out_dir="$(realpath -m -- "${1:-"${example_dir}/target/web"}")"
mkdir -p -- "${out_dir}"

# Compile the whiteboard and generate the JavaScript loader for it.
wasm-pack build \
    "${example_dir}" \
    --target web \
    --release \
    --no-pack \
    --no-typescript \
    --out-name whiteboard_wasm \
    --out-dir "${out_dir}"

cp -- "${example_dir}"/www/* "${out_dir}/"
rm -f -- "${out_dir}/.gitignore"
