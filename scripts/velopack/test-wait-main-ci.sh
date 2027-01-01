#!/usr/bin/env bash
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
target="$here/wait-main-ci.sh"
work="$(mktemp -d)"
cleanup() { [[ "${TEST_KEEP_TEMP:-}" == "1" ]] || rm -rf "$work"; }
trap cleanup EXIT

repository='1llum1n4t1s/remnifold'
sha='0123456789abcdef0123456789abcdef01234567'
other='ffffffffffffffffffffffffffffffffffffffff'
tag='v9.9.9'

printf '{"name":"remnifold","version":"9.9.9"}' >"$work/plugin.json"
printf '{"name":"remnifold","version":"9.9.8"}' >"$work/plugin-old.json"

cat >"$work/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == "api" ]] || { echo "stub gh: unsupported: $*" >&2; exit 2; }
path="$2"
echo "$path" >>"$STUB_DIR/calls.log"
numbered() {
  local count file
  count="$(cat "$STUB_DIR/$1.count" 2>/dev/null || echo 0)"
  count=$((count + 1))
  echo "$count" >"$STUB_DIR/$1.count"
  file="$STUB_DIR/$1.$count.json"
  if [[ ! -f "$file" ]]; then
    file="$(ls "$STUB_DIR"/"$1".*.json | sort -V | tail -n 1)"
  fi
  cat "$file"
}
case "$path" in
  repos/1llum1n4t1s/remnifold) printf '{"default_branch":"main"}' ;;
  */git/ref/tags/*) numbered tag ;;
  */compare/*)
    if [[ -f "$STUB_DIR/compare.json" ]]; then cat "$STUB_DIR/compare.json"; else printf '{"status":"ahead","behind_by":0,"ahead_by":3}'; fi
    ;;
  *"/runs?"*) numbered runs ;;
  *) echo "stub gh: unexpected path: $path" >&2; exit 2 ;;
esac
STUB
chmod +x "$work/gh"

run_json() {
  local conclusion="null"
  [[ -n "$2" ]] && conclusion="\"$2\""
  printf '{"total_count":1,"workflow_runs":[{"id":4242,"run_attempt":2,"status":"%s","conclusion":%s,"head_sha":"%s","head_branch":"%s","event":"push","path":".github/workflows/ci.yml","repository":{"full_name":"%s"},"head_repository":{"full_name":"%s"}}]}' \
    "$1" "$conclusion" "$3" "$4" "$repository" "$repository"
}
tag_json() {
  printf '{"ref":"refs/tags/%s","object":{"type":"%s","sha":"%s"}}' "$tag" "$1" "$2"
}

failures=0
seed() {
  mkdir -p "$work/$1"
  tag_json commit "$sha" >"$work/$1/tag.1.json"
  run_json completed success "$sha" main >"$work/$1/runs.1.json"
}
check() {
  local name="$1" expected="$2" dir="$work/$1" code=0
  shift 2
  local started=$SECONDS
  env STUB_DIR="$dir" GH_BIN="$work/gh" GITHUB_REPOSITORY="$repository" GITHUB_SHA="$sha" \
    GITHUB_REF="refs/tags/$tag" GITHUB_REF_TYPE=tag GITHUB_REF_NAME="$tag" \
    REMNIFOLD_PLUGIN_MANIFEST="$work/plugin.json" \
    GATE_INTERVAL_SECONDS=1 GATE_DISCOVERY_SECONDS=2 GATE_TIMEOUT_SECONDS=4 PYTHON_BIN="${PYTHON_BIN:-python3}" \
    "$@" bash "$target" >"$dir/out.log" 2>&1 || code=$?
  local elapsed=$((SECONDS - started))
  if [[ "$code" == "$expected" ]]; then
    echo "ok   $name (exit $code, ${elapsed}s)"
  else
    echo "FAIL $name: expected exit $expected, got $code"
    sed 's/^/     | /' "$dir/out.log"
    failures=$((failures + 1))
  fi
}
calls() {
  if [[ -f "$work/$1/calls.log" ]]; then grep -c -- "$2" "$work/$1/calls.log" || true; else echo 0; fi
}
expect_calls() {
  local actual
  actual="$(calls "$1" "$2")"
  [[ "$actual" == "$3" ]] || { echo "FAIL $1: expected $3 call(s) matching $2, got $actual"; failures=$((failures + 1)); }
}

seed success
check success 0
expect_calls success '/git/ref/tags/v9.9.9' 2
expect_calls success 'branch=main' 1

seed progress
run_json in_progress "" "$sha" main >"$work/progress/runs.1.json"
run_json completed success "$sha" main >"$work/progress/runs.2.json"
check progress 0

seed failure
run_json completed failure "$sha" main >"$work/failure/runs.1.json"
check failure 1
expect_calls failure '/runs?' 1

seed release-branch
run_json completed success "$sha" release/9.9.9 >"$work/release-branch/runs.1.json"
check release-branch 1
grep -q 'No ci.yml push run on main' "$work/release-branch/out.log" || { echo "FAIL release-branch: expected the discovery failure"; failures=$((failures + 1)); }

seed other-commit
run_json completed success "$other" main >"$work/other-commit/runs.1.json"
check other-commit 1

seed annotated
tag_json tag "$sha" >"$work/annotated/tag.1.json"
check annotated 1
expect_calls annotated '/runs?' 0

seed moved-tag
tag_json commit "$other" >"$work/moved-tag/tag.1.json"
check moved-tag 1
expect_calls moved-tag '/runs?' 0

seed moved-later
tag_json commit "$other" >"$work/moved-later/tag.2.json"
check moved-later 1
expect_calls moved-later '/runs?' 1

seed not-ancestor
printf '{"status":"diverged","behind_by":1,"ahead_by":2}' >"$work/not-ancestor/compare.json"
check not-ancestor 1
expect_calls not-ancestor '/runs?' 0

seed behind
printf '{"status":"behind","behind_by":1,"ahead_by":0}' >"$work/behind/compare.json"
check behind 1

seed version
check version 1 REMNIFOLD_PLUGIN_MANIFEST="$work/plugin-old.json"
expect_calls version '' 0

seed branch-ref
check branch-ref 1 GITHUB_REF=refs/heads/v9.9.9 GITHUB_REF_TYPE=branch
expect_calls branch-ref '' 0

seed rc-tag
check rc-tag 1 GITHUB_REF=refs/tags/v9.9.9-rc1 GITHUB_REF_NAME=v9.9.9-rc1
expect_calls rc-tag '' 0

seed zero
check zero 1 GITHUB_REF=refs/tags/v09.9.9 GITHUB_REF_NAME=v09.9.9
expect_calls zero '' 0

seed mismatched-ref
check mismatched-ref 1 GITHUB_REF=refs/tags/v9.9.8
expect_calls mismatched-ref '' 0

if (( failures > 0 )); then
  echo "$failures check(s) failed." >&2
  exit 1
fi
echo "All checks passed."
