#!/usr/bin/env bash
# Publishes the workspace's crates to crates.io at the manifest's version.
#
#   CARGO_REGISTRY_TOKEN=... bash .github/scripts/publish.sh
#
# The release workflow runs it, from the repository's root. Each crate is published after the
# crates it depends on. A crate that crates.io already has at the version is skipped, so a run
# that stopped halfway can be started again from the same commit.
#
# crates.io lets an account publish five new crates at once, then one every ten minutes. When it
# refuses a publish for that, the script waits and tries again. It also waits when the index
# doesn't list yet a crate it has just published, which the next crate needs.
#
# Nothing is built here: `--no-verify` leaves that to `cargo package --workspace`, which the gate
# runs, so that no dependency's build script runs while the token is in the environment.
set -euo pipefail

: "${CARGO_REGISTRY_TOKEN:?set CARGO_REGISTRY_TOKEN to a crates.io token that may publish these crates}"

# Each after the crates it depends on.
crates=(
    laravel-lamport-core
    laravel-lamport-macros
    laravel-lamport-store
    laravel-lamport-commands
    laravel-lamport-processors
    laravel-lamport
)
# Seconds to wait when crates.io limits new crates: its ten minutes, and a little more.
limit_wait=${LAMPORT_PUBLISH_WAIT:-630}
# Seconds to wait for the index to list a crate published a moment ago.
index_wait=${LAMPORT_INDEX_WAIT:-60}
tries=6
# What Cargo says when the index doesn't list yet a crate published a moment ago.
# shellcheck disable=SC2016 # The backticks are Cargo's, around the crate's name.
not_listed='no matching package named `laravel-lamport|failed to select a version for the requirement `laravel-lamport'

# `cargo pkgid` ends with `#0.1.0`, or with `#laravel-lamport@0.1.0` in a folder of another name.
version=$(cargo pkgid -p laravel-lamport)
version=${version##*#}
version=${version##*@}

listing=$(mktemp)
trap 'rm -f "$listing"' EXIT

# Succeeds when crates.io's index lists the crate at the version.
published() {
    local name=$1 status
    status=$(curl --silent --show-error --output "$listing" --write-out '%{http_code}' \
        "https://index.crates.io/${name:0:2}/${name:2:2}/$name") || status=unreachable
    case $status in
    200) grep --quiet --fixed-strings "\"vers\":\"$version\"" "$listing" ;;
    404) return 1 ;;
    *)
        echo "publish: the index answered $status for $name" >&2
        exit 1
        ;;
    esac
}

for name in "${crates[@]}"; do
    if published "$name"; then
        echo "publish: $name $version is already on crates.io"
        continue
    fi

    try=1
    until output=$(cargo publish --locked --no-verify -p "$name" 2>&1); do
        echo "$output" >&2
        if grep --quiet 'already exists on' <<<"$output"; then
            break
        fi
        if [ "$try" -ge "$tries" ]; then
            echo "publish: $name $version was not published after $tries tries" >&2
            exit 1
        fi
        if grep --quiet 'try again after' <<<"$output"; then
            echo "publish: crates.io limits new crates, trying $name again in $limit_wait seconds" >&2
            sleep "$limit_wait"
        elif grep --quiet --extended-regexp "$not_listed" <<<"$output"; then
            echo "publish: the index doesn't list what $name needs yet, trying again in $index_wait seconds" >&2
            sleep "$index_wait"
        else
            echo "publish: $name $version was not published" >&2
            exit 1
        fi
        try=$((try + 1))
    done
    echo "publish: $name $version is on crates.io"
done
