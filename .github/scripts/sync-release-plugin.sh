#!/usr/bin/env bash
set -euo pipefail

branch=${1:?expected a release-plz branch name}
if [[ "$branch" != release-plz-* ]]; then
    echo "Expected a release-plz branch, got $branch" >&2
    exit 1
fi
ref="refs/heads/$branch"
git check-ref-format "$ref"
git fetch --no-tags origin "$ref"
release_head=$(git rev-parse 'FETCH_HEAD^{commit}')

# Run the generator from main. Only the workspace version comes from the PR.
if ! git diff --quiet HEAD "$release_head" -- plugins/build_plugin.py; then
    echo "The release PR and main use different plugin generators" >&2
    exit 1
fi
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
git archive HEAD plugins/build_plugin.py crates/redisctl-mcp/skills | tar -x -C "$scratch"
git show "$release_head:Cargo.toml" > "$scratch/Cargo.toml"
python3 -I "$scratch/plugins/build_plugin.py"

# Start from the complete release tree and stage only its two versioned manifests.
export GIT_INDEX_FILE="$scratch/release.index"
git read-tree "$release_head"
git --work-tree="$scratch" add -- plugins/redisctl-mcp/{plugin.json,.claude-plugin/plugin.json}
if git diff --cached --quiet "$release_head"; then
    echo "Release plugin manifests are current"
    exit 0
fi

# Release-plz preserves the PR on refresh when follow-up commits have a bot author.
tree=$(git write-tree)
commit=$(git -c 'user.name=github-actions[bot]' \
    -c 'user.email=41898282+github-actions[bot]@users.noreply.github.com' \
    commit-tree "$tree" -p "$release_head" -m 'chore(mcp): sync release plugin manifests')
# The commit is a direct child of the observed tip. The lease also prevents
# recreating the branch if the release PR merged while generation was running.
git push --force-with-lease="$ref:$release_head" origin "$commit:$ref"
