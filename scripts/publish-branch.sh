#!/usr/bin/env bash
# Publishes a directory as the whole content of a branch: one new commit on top
# of what the branch had, pushed to origin. A branch that doesn't exist yet
# starts on its own, without main's history. A .nojekyll file is added so that
# GitHub Pages serves the files as they are.
#
#   scripts/publish-branch.sh DIR BRANCH MESSAGE
#
# Run it inside a clone that can push to origin (actions/checkout leaves the
# token for that). The clone's checkout and index are not touched. If DIR holds
# exactly what the branch already has, nothing is pushed.
set -euo pipefail

if [[ $# -ne 3 || ! -d "${1:-}" ]]; then
  sed -n '2,11p' "$0" >&2
  exit 2
fi
src="$1"
branch="$2"
message="$3"
gitdir="$(git rev-parse --absolute-git-dir)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# What the branch has now. ls-remote exits with 2 when there is no such branch.
parent=()
rc=0
git ls-remote --exit-code --heads origin "refs/heads/${branch}" >/dev/null || rc=$?
case "$rc" in
  0)
    # A shallow clone (like actions/checkout's) only needs the tip.
    depth=()
    [[ "$(git rev-parse --is-shallow-repository)" == true ]] && depth=(--depth=1)
    git fetch --quiet "${depth[@]}" origin "refs/heads/${branch}"
    parent=(-p "$(git rev-parse FETCH_HEAD)")
    ;;
  2) echo "${branch} doesn't exist yet; starting it" ;;
  *) echo "error: can't list the branches of origin" >&2; exit 1 ;;
esac

# The files as a tree, through an index of our own.
mkdir "$tmp/site"
cp -R "$src/." "$tmp/site/"
touch "$tmp/site/.nojekyll"
export GIT_INDEX_FILE="$tmp/index"
git -C "$tmp/site" --git-dir="$gitdir" --work-tree=. add --all --force .
tree="$(git write-tree)"

if [[ ${#parent[@]} -gt 0 && "$(git rev-parse "${parent[1]}^{tree}")" == "$tree" ]]; then
  echo "${branch} already has exactly these files; nothing to publish"
  exit 0
fi

commit="$(git commit-tree "$tree" "${parent[@]}" -m "$message")"
git push --quiet origin "${commit}:refs/heads/${branch}"
echo "${branch} is now ${commit}: $(git ls-tree -r --name-only "$commit" | wc -l) files"
