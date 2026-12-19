#!/usr/bin/env bash
# Build the bilingual Zensical documentation site into repo-root site/
# (English in site/, Simplified Chinese in site/zh/).
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
cd -- "$repo_root"

python_version=${DOCS_PYTHON_VERSION:-3.13}
venv="$repo_root/docs/.venv"

uv python install --managed-python --no-bin "$python_version"
uv venv --managed-python --python "$python_version" --clear "$venv"
(cd docs && uv pip install --quiet --python "$venv/bin/python" -r pyproject.toml)

"$venv/bin/zensical" build -f docs/zensical.toml --clean --strict
"$venv/bin/zensical" build -f docs/zensical.zh.toml --clean --strict

rm -rf -- "$repo_root/site"
mv -- "$repo_root/docs/site" "$repo_root/site"
