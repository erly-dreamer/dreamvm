# shellcheck shell=sh
# Resolve the checkout from the plugin location so source builds still work
# when mise invokes the hook through a directory symlink.
REPO_ROOT="$(dirname "$PLUGIN_DIR")"
CHECKOUT_VERSION=
if [ -f "$REPO_ROOT/Cargo.toml" ] && [ -f "$REPO_ROOT/crates/dreamvm-cli/Cargo.toml" ]; then
    # Read by the hooks that source this file.
    # shellcheck disable=SC2034
    CHECKOUT_VERSION="$(awk -F'"' '
        /^\[workspace\.package\][[:space:]]*$/ { in_package=1; next }
        /^\[/ { in_package=0 }
        in_package && /^version[[:space:]]*=/ { print $2; exit }
    ' "$REPO_ROOT/Cargo.toml")"
fi

# Preserve HTTP 404 as a distinct result for the source fallback.
download() {
    download_path=$1
    download_url=$2
    shift 2
    if command -v curl >/dev/null 2>&1; then
        if status="$(curl -fsSL --connect-timeout 10 -o "$download_path" -w '%{http_code}' \
            "$@" "$download_url" 2>"$download_path.err")"; then
            return 0
        fi
    elif command -v wget >/dev/null 2>&1; then
        if wget -nv -S --connect-timeout=10 --tries=1 -O "$download_path" \
            "$@" "$download_url" 2>"$download_path.err"; then
            return 0
        fi
        status="$(awk '$1 ~ /^HTTP\// { status=$2 } END { print status }' "$download_path.err")"
    else
        echo "mise-dream: install curl or wget to download GitHub releases" >&2
        return 1
    fi
    if [ "$status" = 404 ]; then
        return 44
    fi
    cat "$download_path.err" >&2
    return 1
}
