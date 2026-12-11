#!/usr/bin/env bash
# Retoma somente rascunhos do mesmo commit. A publicação acontece após conferir os assets.
set -euo pipefail
tag="$1"
commit="$2"
draft="$3"
notes="$4"
shift 4
[[ $# -gt 0 ]]

release_json() {
    gh release view "$tag" --json isDraft,targetCommitish,assets
}

if ! release="$(release_json)"; then
    if [ -n "$(git ls-remote --tags origin "refs/tags/$tag")" ]; then
        echo "A tag $tag já existe." >&2
        exit 1
    fi
    gh release create "$tag" --target "$commit" --draft --title "my-gui $tag" --notes-file "$notes" || true
    release="$(release_json)"
fi

jq -e --arg commit "$commit" '.isDraft and .targetCommitish == $commit' <<< "$release" >/dev/null
has_asset() {
    local digest
    digest="$(sha256sum < "$1")"
    jq -e --arg name "${1##*/}" --arg digest "sha256:${digest%% *}" \
        'any(.assets[]; .name == $name and .digest == $digest and .state == "uploaded")' <<< "$release" >/dev/null
}
for file in "$@"; do
    test -s "$file"
    if ! has_asset "$file"; then
        gh release upload "$tag" "$file" --clobber
    fi
done
release="$(release_json)"
for file in "$@"; do
    has_asset "$file"
done
if [[ $draft != true ]]; then
    gh release edit "$tag" --draft=false --latest || true
    release_json | jq -e '.isDraft == false' >/dev/null
fi
