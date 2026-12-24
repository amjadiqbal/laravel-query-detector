#!/usr/bin/env bash
# Install the packaged crate (exactly what `cargo package` ships) into a fresh
# laravel/rust skeleton app and add the routes and test from this folder.
# Usage: ci/consumer/setup.sh <unpacked-crate-dir> <app-dir>
set -euo pipefail
crate_dir=$(cd "$1" && pwd)
app_dir=$2
here=$(cd "$(dirname "$0")" && pwd)

git clone --depth 1 --branch 0.x https://github.com/laravel/rust "$app_dir"
cd "$app_dir"

cat >> Cargo.toml <<TOML

[dependencies.laravel-query-detector]
path = "$crate_dir"
TOML

cp "$here/qd.rs" src/routes/qd.rs
cp "$here/qd_test.rs" tests/query_detector.rs

python3 - <<'PY'
import pathlib
mod = pathlib.Path("src/routes/mod.rs")
mod.write_text(mod.read_text() + "\npub mod qd;\n")
api = pathlib.Path("src/routes/api.rs")
s = api.read_text()
assert "pub fn routes(route: &mut Router) {" in s, s
s = s.replace("pub fn routes(route: &mut Router) {", "pub fn routes(route: &mut Router) {\n    crate::routes::qd::routes(route);", 1)
api.write_text(s)
app = pathlib.Path("src/app.rs")
s = app.read_text()
assert "Application::configure()" in s
s = s.replace("Application::configure()", "Application::configure()\n        .with_providers(|providers| {\n            providers.add(laravel_query_detector::QueryDetectorServiceProvider);\n        })", 1)
app.write_text(s)
PY
grep -n "qd\|query_detector" src/app.rs src/routes/api.rs src/routes/mod.rs Cargo.toml
