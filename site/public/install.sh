#!/bin/sh
# WHATOMATO_RELEASE_BASE replaces the GitHub download prefix so a test can
# serve a fake release. It is not part of the install people use.
set -eu

repo=habibium/whatomato

die() {
	printf '%s\n' "$1" >&2
	exit 1
}

fetch() {
	url=$1
	dest=$2
	if command -v curl >/dev/null 2>&1; then
		curl -fsSL --proto '=https,http,file' -o "$dest" "$url"
	elif command -v wget >/dev/null 2>&1; then
		wget -q -O "$dest" "$url"
	else
		die "Install curl or wget, then run this again."
	fi
}

latest_version() {
	if command -v curl >/dev/null 2>&1; then
		url=$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${repo}/releases/latest")
		tag=${url##*/}
	elif command -v wget >/dev/null 2>&1; then
		body=$(wget -q -O - "https://api.github.com/repos/${repo}/releases/latest")
		tag=$(printf '%s\n' "$body" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\(v[^"]*\)".*/\1/p' | head -n 1)
	else
		die "Install curl or wget, then run this again."
	fi
	case $tag in
	v*) printf '%s\n' "${tag#v}" ;;
	*) return 1 ;;
	esac
}

# sha256sum -c looks up the name in the current directory.
check_archive() {
	archive=$1
	dir=$2
	found=
	cr=$(printf '\r')
	while IFS= read -r line || [ -n "$line" ]; do
		line=${line%"$cr"}
		case $line in
		*"  $archive" | *" *$archive")
			printf '%s\n' "$line" >"$dir/check"
			found=1
			break
			;;
		esac
	done <"$dir/SHA256SUMS"
	if [ -z "$found" ]; then
		die "SHA256SUMS has no entry for ${archive}."
	fi
	saved=$(pwd)
	cd "$dir"
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum -c check || die "The checksum did not match. Nothing was installed."
	elif command -v shasum >/dev/null 2>&1; then
		shasum -a 256 -c check || die "The checksum did not match. Nothing was installed."
	else
		die "Install sha256sum or shasum, then run this again."
	fi
	cd "$saved"
}

on_path() {
	dir=$1
	rest=${PATH:-}
	while [ -n "$rest" ]; do
		entry=${rest%%:*}
		case $rest in
		*:*) rest=${rest#*:} ;;
		*) rest= ;;
		esac
		entry=${entry%/}
		if [ "$entry" = "$dir" ]; then
			return 0
		fi
	done
	return 1
}

uname_s=$(uname -s)
case $uname_s in
MINGW* | MSYS* | CYGWIN* | Windows_NT)
	printf '%s\n' \
		"This installer does not support Windows." \
		"Download whatomato-<version>-x86_64-pc-windows-msvc.zip from" \
		"https://github.com/${repo}/releases" \
		"extract whatomato.exe, and put it on your PATH."
	exit 1
	;;
esac

uname_m=$(uname -m)
case $uname_m in
x86_64 | amd64) arch=x86_64 ;;
aarch64 | arm64) arch=aarch64 ;;
*) die "This installer does not support ${uname_m}." ;;
esac

case $uname_s in
Linux) target=${arch}-unknown-linux-musl ;;
Darwin) target=${arch}-apple-darwin ;;
*) die "This installer does not support ${uname_s}." ;;
esac

version=${WHATOMATO_VERSION:-}
case $version in
v*) version=${version#v} ;;
esac

base=${WHATOMATO_RELEASE_BASE:-}
if [ -n "$base" ]; then
	base=${base%/}
	case $base in
	http://* | https://* | file://*) ;;
	*) die "WHATOMATO_RELEASE_BASE must start with http://, https:// or file://." ;;
	esac
	if [ -z "$version" ]; then
		die "Set WHATOMATO_VERSION when WHATOMATO_RELEASE_BASE is set."
	fi
else
	if [ -z "$version" ]; then
		version=$(latest_version) || die "Could not find the latest release."
	fi
	base="https://github.com/${repo}/releases/download/v${version}"
fi

case $version in
*[!0-9A-Za-z._-]* | *..* | .* | *.) die "The version '${version}' is not a release number." ;;
esac
if [ -z "$version" ]; then
	die "Could not find the latest release."
fi

archive=whatomato-${version}-${target}.tar.gz
tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT INT TERM

fetch "${base}/${archive}" "$tmpdir/$archive"
fetch "${base}/SHA256SUMS" "$tmpdir/SHA256SUMS"
check_archive "$archive" "$tmpdir"

# The member name is the whole check: tar would follow ../ out of the temp directory.
members=$(tar -tzf "$tmpdir/$archive")
if [ "$members" != "whatomato" ]; then
	die "The archive should contain only whatomato."
fi
tar -xzf "$tmpdir/$archive" -C "$tmpdir"
if [ -L "$tmpdir/whatomato" ] || [ ! -f "$tmpdir/whatomato" ]; then
	die "The archive does not contain whatomato."
fi

install_dir=${WHATOMATO_INSTALL_DIR:-$HOME/.local/bin}
mkdir -p "$install_dir"
install_dir=$(cd "$install_dir" && pwd)
install_dir=${install_dir%/}
rm -f "$install_dir/whatomato"
mv "$tmpdir/whatomato" "$install_dir/whatomato"
chmod 755 "$install_dir/whatomato"

printf 'Installed %s\n' "$install_dir/whatomato"
if on_path "$install_dir"; then
	exit 0
fi
printf '%s is not on PATH.\n' "$install_dir"
printf 'Add it for this shell with:\n'
printf '  export PATH="%s:%sPATH"\n' "$install_dir" '$'
