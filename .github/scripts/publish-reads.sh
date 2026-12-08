#!/usr/bin/env bash
# Publishes `reads.json` of a main commit to an orphan `reads` branch (`reads/<sha>/<corpus>.json`),
# keeping the newest 50 commits so PR runs can fetch their base commit's read baseline over HTTPS
# without relying solely on the ephemeral Actions cache.
#   publish-reads.sh <artifacts-dir>
# Needs SAFE_SHA and an authenticated git checkout (`actions/checkout` with `contents: write`).
set -euo pipefail

dir=${1:?usage: publish-reads.sh <artifacts-dir>}
sha=${SAFE_SHA:?SAFE_SHA is not set}
branch="reads"
keep_commits=50

work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/reads-branch.XXXXXX")
cleanup() {
  git worktree remove --force "$work" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT

if git ls-remote --exit-code --heads origin "$branch" >/dev/null 2>&1; then
  git fetch --depth=1 origin "$branch"
  git worktree add --detach "$work" FETCH_HEAD
else
  git clone --no-checkout --local . "$work"
  git -C "$work" remote set-url origin "$(git remote get-url origin)"
  git -C "$work" checkout --orphan "$branch"
  git -C "$work" rm -rf --ignore-unmatch . >/dev/null 2>&1 || true
fi

mkdir -p "$work/reads/$sha"
copied=0
for corpus in pdfium pdfjs; do
  src="$dir/reads-$corpus/reads.json"
  if [ -f "$src" ]; then
    cp "$src" "$work/reads/$sha/$corpus.json"
    copied=$((copied + 1))
  fi
done

if [ "$copied" = 0 ]; then
  echo "No reads.json files found in $dir; skipping publish."
  exit 0
fi

history="$work/reads/history.txt"
{
  if [ -f "$history" ]; then
    grep -Fxv "$sha" "$history" || true
  fi
  echo "$sha"
} | tail -n "$keep_commits" > "$history.tmp"
mv "$history.tmp" "$history"

for entry in "$work/reads"/*; do
  [ -d "$entry" ] || continue
  name=$(basename "$entry")
  if ! grep -Fxq "$name" "$history"; then
    rm -rf "$entry"
  fi
done

git -C "$work" add -A reads
if git -C "$work" diff --cached --quiet; then
  echo "Reads for ${sha::7} are already up to date on $branch."
  exit 0
fi

git -C "$work" \
  -c user.name="github-actions[bot]" \
  -c user.email="41898282+github-actions[bot]@users.noreply.github.com" \
  commit -m "Record reads for ${sha::7}"

git -C "$work" push origin "HEAD:refs/heads/$branch"
