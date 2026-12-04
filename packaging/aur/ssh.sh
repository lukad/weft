#!/usr/bin/env bash
# Runs ssh with the private key in AUR_SSH_KEY and the AUR's pinned host key.
#
#   packaging/aur/ssh.sh aur@aur.archlinux.org list-repos
#   GIT_SSH=/abs/path/packaging/aur/ssh.sh GIT_SSH_VARIANT=ssh git clone ssh://aur@aur.archlinux.org/weft.git
set -euo pipefail

: "${AUR_SSH_KEY:?AUR_SSH_KEY is not set}"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
printf '%s\n' "$AUR_SSH_KEY" > "$dir/key"
chmod 600 "$dir/key"
# Published on https://aur.archlinux.org as SHA256:RFzBCUItH9LZS0cKB5UE6ceAYhBD5C8GeOBip8Z11+4.
echo "aur.archlinux.org ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEuBKrPzbawxA/k2g6NcyV5jmqwJ2s+zpgZGZ7tpLIcN" \
    > "$dir/known_hosts"
ssh -i "$dir/key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile="$dir/known_hosts" "$@"
