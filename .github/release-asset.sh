#!/usr/bin/env bash
# Release assets of the daily workflow, shared by the cache and jj releases. With DRY_RUN=true
# it computes and lists everything but uploads and deletes nothing.
#
#   release-asset.sh upload REPO TAG FILE    upload FILE and FILE.sha256, check the stored digest
#   release-asset.sh prune REPO TAG PREFIX   keep the newest 2 PREFIX-<time>.tar.zst assets
set -euo pipefail

cmd=$1 repo=$2 tag=$3

case $cmd in
upload)
  file=$4
  name=$(basename "$file")
  cd "$(dirname "$file")"
  sha256sum "$name" > "$name.sha256"
  sha=$(cut -d' ' -f1 "$name.sha256")
  size=$(stat -c %s "$name")
  echo "$name: $size bytes, sha256 $sha"
  if [ "${DRY_RUN:-}" = true ]; then
    echo "dry run: $name and $name.sha256 not uploaded to $repo $tag"
  else
    # new names only: --clobber would delete the old asset before uploading
    gh release upload "$tag" -R "$repo" "$name" "$name.sha256"
    got=$(gh api "repos/$repo/releases/tags/$tag" \
      --jq ".assets[] | select(.name == \"$name\") | [.state, .size, .digest] | @tsv")
    if [ "$got" != "$(printf 'uploaded\t%s\tsha256:%s' "$size" "$sha")" ]; then
      echo "::error::uploaded asset does not match: $got"
      exit 1
    fi
  fi
  rm "$name.sha256"
  ;;
prune)
  prefix=$4
  names=$(gh api "repos/$repo/releases/tags/$tag" --jq '.assets[].name' |
    { grep -E "^$prefix-[0-9TZ]+\.tar\.zst$" || true; } | sort -r)
  echo "$repo $tag: $(grep -c . <<< "$names") $prefix assets, keeping the newest 2"
  tail -n +3 <<< "$names" |
    while read -r old; do
      if [ "${DRY_RUN:-}" = true ]; then
        echo "dry run: $old not deleted from $repo $tag"
        continue
      fi
      echo "deleting $old"
      gh release delete-asset "$tag" -R "$repo" "$old" -y
      gh release delete-asset "$tag" -R "$repo" "$old.sha256" -y || true
    done
  ;;
*)
  echo "unknown command $cmd" >&2
  exit 2
  ;;
esac
