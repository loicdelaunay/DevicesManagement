#!/usr/bin/env bash
# Prépare une release : version, tag et plateformes à construire.
#
# Entrées (facultatives) :
#   - message du dernier commit, lignes « Release: windows, android » et « Version: 1.4.0 »
#   - $INPUT_PLATFORMS / $INPUT_VERSION (déclenchement manuel)
# Sans ligne « Release: », toutes les plateformes sont publiées. « [skip release] » dans le titre
# du commit n'en publie aucune.
#
# Version automatique depuis le dernier tag vX.Y.Z (commits conventionnels) :
#   « feat » → mineure, « fix »/autres → correctif, « ! » ou « BREAKING CHANGE » → majeure
#   (mineure tant que la version est 0.x). Premier tag : version du Cargo.toml.
#
# Sortie : lignes clé=valeur (ajoutées à $GITHUB_OUTPUT si défini).
set -euo pipefail

message=$(git log -1 --format=%B)
trailer() { printf '%s\n' "$message" | sed -n "s/^$1:[[:space:]]*//Ip" | tail -1; }

skip=false
# Seul le titre du commit compte (le corps peut citer « [skip release] » sans effet).
subject=$(printf '%s\n' "$message" | head -1)
if [ -z "${INPUT_PLATFORMS:-}" ] && printf '%s' "$subject" | grep -qiF '[skip release]'; then skip=true; fi

platforms=${INPUT_PLATFORMS:-}
[ -z "$platforms" ] && platforms=$(trailer Release)
[ -z "$platforms" ] && platforms=all
platforms=$(printf '%s' "$platforms" | tr '[:upper:]' '[:lower:]' | tr ',;' '  ')

want() {
    local p
    for p in $platforms; do
        case "$p" in
            all|tout|toutes) return 0 ;;
            server|serveur|linux-server) [ "$1" = server ] && return 0 ;;
            linux|linux-desktop|desktop-linux) [ "$1" = linux ] && return 0 ;;
            mac|macos|osx) [ "$1" = macos ] && return 0 ;;
            win|windows) [ "$1" = windows ] && return 0 ;;
            "$1") return 0 ;;
        esac
    done
    return 1
}

last_tag=$(git describe --tags --abbrev=0 --match 'v[0-9]*.[0-9]*.[0-9]*' 2>/dev/null || true)
version=${INPUT_VERSION:-}
[ -z "$version" ] && version=$(trailer Version)
version=${version#v}
if [ -z "$version" ]; then
    if [ -z "$last_tag" ]; then
        version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
    else
        IFS=. read -r major minor patch <<< "${last_tag#v}"
        log=$(git log --format='%s%n%b' "$last_tag"..HEAD)
        if printf '%s\n' "$log" | grep -qE '^[a-z]+(\([^)]*\))?!:|BREAKING CHANGE'; then
            if [ "$major" -eq 0 ]; then minor=$((minor + 1)); patch=0; else major=$((major + 1)); minor=0; patch=0; fi
        elif printf '%s\n' "$log" | grep -qE '^feat(\([^)]*\))?:'; then
            minor=$((minor + 1)); patch=0
        else
            patch=$((patch + 1))
        fi
        version="$major.$minor.$patch"
    fi
fi
if ! printf '%s' "$version" | grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$'; then
    echo "version invalide : $version" >&2
    exit 1
fi
# Ne jamais réutiliser un tag existant.
while git rev-parse -q --verify "refs/tags/v$version" >/dev/null; do
    IFS=. read -r major minor patch <<< "$version"
    version="$major.$minor.$((patch + 1))"
done
IFS=. read -r major minor patch <<< "$version"

out() {
    echo "$1=$2"
    if [ -n "${GITHUB_OUTPUT:-}" ]; then echo "$1=$2" >> "$GITHUB_OUTPUT"; fi
}
out skip "$skip"
out version "$version"
out tag "v$version"
out previous_tag "$last_tag"
out version_code "$((major * 1000000 + minor * 1000 + patch))"
for p in windows macos linux android server; do
    if [ "$skip" = false ] && want "$p"; then out "$p" true; else out "$p" false; fi
done
