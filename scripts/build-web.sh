#!/bin/sh
# Build the WebAssembly crystalX client and embed it into the native crystalx binary.
set -eu

cargo build -p crystalx-wasm --target wasm32-unknown-unknown --profile wasm-release
cp target/wasm32-unknown-unknown/wasm-release/crystalx_wasm.wasm web/crystalx.wasm
cargo build --release "$@"
echo "Built target/release/crystalx with embedded web/crystalx.wasm"
