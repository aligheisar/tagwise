#!/usr/bin/env bash
set -euo pipefail

tag=${1:?Pass a published GitHub release tag}
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "Expected a vMAJOR.MINOR.PATCH release tag" >&2
  exit 1
fi
version=${tag#v}
recipes=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

umask 077
validate_only=${VALIDATE_ONLY:-false}
if [[ "$validate_only" != true ]]; then
  printf '%s\n' "${AUR_SSH_PRIVATE_KEY:?Configure the AUR_SSH_PRIVATE_KEY secret}" > "$scratch/aur-key"
  printf '%s\n' "${AUR_KNOWN_HOSTS:?Configure the AUR_KNOWN_HOSTS variable}" > "$scratch/known_hosts"
  export GIT_SSH_COMMAND="ssh -i '$scratch/aur-key' -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile='$scratch/known_hosts'"
fi
unset AUR_SSH_PRIVATE_KEY

builder=()
if (( EUID == 0 )); then
  chmod 711 "$scratch"
  builder=(runuser -u builder --)
fi

source_archive="tagwise-$version-source.tar.gz"
binary_archive="tagwise-$version-x86_64-unknown-linux-gnu.tar.gz"
if [[ $(gh release view "$tag" --json isDraft --jq .isDraft) != false ]]; then
  echo "The GitHub release $tag must be published" >&2
  exit 1
fi
gh release download "$tag" --dir "$scratch" \
  --pattern SHA256SUMS --pattern "$source_archive" --pattern "$binary_archive"
unset GH_TOKEN
for archive in "$source_archive" "$binary_archive"; do
  checksum=$(cd "$scratch" && sha256sum "$archive")
  if ! grep -Fxq -- "$checksum" "$scratch/SHA256SUMS"; then
    echo "Missing or incorrect release checksum for $archive" >&2
    exit 1
  fi
done

pending=()
for package in tagwise tagwise-bin; do
  checkout="$scratch/$package"
  if [[ "$validate_only" != true ]]; then
    git clone "ssh://aur@aur.archlinux.org/$package.git" "$checkout"
  fi

  if [[ -f "$checkout/.SRCINFO" ]]; then
    current_version=$(awk '$1 == "pkgver" && $2 == "=" {print $3; exit}' "$checkout/.SRCINFO")
    if [[ -z "$current_version" ]]; then
      echo "Could not read the published version of $package" >&2
      exit 1
    fi
    if (( $(vercmp "$current_version" "$version") >= 0 )); then
      echo "$package already has version $current_version"
      continue
    fi
  fi

  archive=$source_archive
  if [[ "$package" == tagwise-bin ]]; then
    archive=$binary_archive
  fi
  digest=$(sha256sum "$scratch/$archive" | cut -d ' ' -f 1)
  build_dir="$scratch/build-$package"
  mkdir "$build_dir"
  sed -e "s/^pkgver=.*/pkgver=$version/" \
      -e 's/^pkgrel=.*/pkgrel=1/' \
      -e "s/^sha256sums=.*/sha256sums=('$digest')/" \
      "$recipes/$package/PKGBUILD" > "$build_dir/PKGBUILD"
  install -m644 "$scratch/$archive" "$build_dir/"
  if (( EUID == 0 )); then
    chown -R builder:builder "$build_dir"
  fi

  (
    cd "$build_dir"
    "${builder[@]}" namcap PKGBUILD
    "${builder[@]}" makepkg --printsrcinfo > .SRCINFO
    "${builder[@]}" makepkg --cleanbuild --clean --noconfirm
    packages=$("${builder[@]}" makepkg --packagelist)
    mapfile -t package_files <<< "$packages"
    "${builder[@]}" namcap "${package_files[@]}"
  )

  if [[ "$validate_only" != true ]]; then
    install -m644 "$build_dir/PKGBUILD" "$build_dir/.SRCINFO" "$checkout/"
    pending+=("$package")
  fi
done

for package in "${pending[@]}"; do
  (
    cd "$scratch/$package"
    git add -- PKGBUILD .SRCINFO
    git -c user.name='Tagwise release automation' \
        -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
        commit -m "Update $package to $version"
    git push origin HEAD:refs/heads/master
  )
done
