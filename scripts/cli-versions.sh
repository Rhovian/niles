#!/bin/bash
set -eu

mode=check
case $#:$* in
    0:) ;;
    1:--update) mode=update ;;
    1:--plan) mode=plan ;;
    *) printf 'Usage: %s [--update | --plan]\n' "$0" >&2; exit 2 ;;
esac
if ! command -v gh >/dev/null; then
    printf 'ERROR: GitHub CLI (gh) is required\n' >&2
    exit 2
fi
root=$(cd -- "${BASH_SOURCE[0]%/*}/.." && pwd)
profiles="$root/src/agents/families.rs"

tested_version() {
    local agent=$1 line id='' value='' count=0 in_profiles=0
    local file=$profiles
    local id_pattern='^[[:space:]]*id:[[:space:]]*"([^"]+)",'
    local version_pattern='^[[:space:]]*tested_version:[[:space:]]*"([^"]+)",'
    case $agent in
        tmux|herdr)
            file="$root/src/$agent.rs"
            version_pattern='^pub\(crate\) const TESTED_VERSION: &str = "([^"]+)";$'
            ;;
        magpie)
            file="$root/src/doctor.rs"
            version_pattern='^const MAGPIE_TESTED_VERSION: &str = "([^"]+)";$'
            ;;
    esac
    if [[ $file != "$profiles" ]]; then
        id=$agent
        in_profiles=1
    fi
    while IFS= read -r line; do
        if [[ $line == 'const PROFILES: &[AgentProfile] = &[' ]]; then
            in_profiles=1
            continue
        fi
        (( in_profiles )) || continue
        [[ $line != '];' || $file != "$profiles" ]] || break
        if [[ $file == "$profiles" && $line =~ $id_pattern ]]; then
            id=${BASH_REMATCH[1]}
        elif [[ $id == "$agent" && $line =~ $version_pattern ]]; then
            value=${BASH_REMATCH[1]}
            count=$((count + 1))
        fi
    done < "$file"
    if (( count != 1 )); then
        printf 'ERROR: cannot read one tested version for %s from %s\n' "$agent" "$file" >&2
        return 1
    fi
    printf '%s' "$value"
}

stable_version() {
    local LC_ALL=C version=${1#rust-v} cli=$2
    version=${version#v}
    local number='(0|[1-9][0-9]*)' pattern expected=major.minor.patch
    if [[ $cli == tmux ]]; then
        pattern="^${number}\\.${number}[a-z]?$"
        expected='major.minor[suffix]'
    else
        pattern="^${number}\\.${number}\\.${number}$"
    fi
    if [[ ! $version =~ $pattern ]]; then
        printf 'ERROR: expected stable %s, got %s\n' "$expected" "$1" >&2
        return 1
    fi
    printf '%s' "$version"
}

newer_than() {
    # gh exposes release metadata, not version ordering:
    # https://cli.github.com/manual/gh_release_view
    local -a latest_parts tested_parts
    local LC_ALL=C i
    IFS=. read -r -a latest_parts <<< "${1%[a-z]}"
    IFS=. read -r -a tested_parts <<< "${2%[a-z]}"
    for i in "${!latest_parts[@]}"; do
        if (( latest_parts[i] > tested_parts[i] )); then return 0; fi
        if (( latest_parts[i] < tested_parts[i] )); then return 1; fi
    done
    # tmux maintenance releases add a letter after the numeric version.
    [[ ${1##*[0-9]} > ${2##*[0-9]} ]]
}

detect_update() {
    local cli=$1 latest=$2 executable npm_root package published
    update_command=()
    remove_command=()
    executable=$(command -v "$cli") || return 1
    if command -v npm >/dev/null; then
        # npm root identifies its global tree, not the owner of a PATH binary:
        # https://docs.npmjs.com/cli/v11/commands/npm-root
        npm_root=$(npm root --global) || return 1
        npm_root=$(realpath "$npm_root") || return 1
        executable=$(realpath "$executable") || return 1
        case $cli:$executable in
            claude:"$npm_root/@anthropic-ai/claude-code/"*) package=@anthropic-ai/claude-code ;;
            codex:"$npm_root/@openai/codex/"*) package=@openai/codex ;;
            pi:"$npm_root/@earendil-works/pi-coding-agent/"*) package=@earendil-works/pi-coding-agent ;;
            pi:"$npm_root/@mariozechner/pi-coding-agent/"*) package=@mariozechner/pi-coding-agent ;;
            *) printf 'ERROR: cannot identify a supported install method for %s (%s)\n' "$cli" "$executable" >&2; return 1 ;;
        esac
        npm_prefix=$(npm prefix --global) || return 1
        method="npm global ($package)"
        if [[ $package == @mariozechner/pi-coding-agent ]]; then
            # The old scope stops at 0.73.1; latest Pi requires its renamed package.
            # https://pi.dev/changelog/2026/5/7/pi-has-a-new-home
            # pi update cannot pin a GitHub release; preflight the new package
            # before removing the old one, rather than relying on npm's dist-tag.
            remove_command=(npm uninstall --global --prefix "$npm_prefix" "$package")
            package=@earendil-works/pi-coding-agent
        fi
        published=$(npm view "$package@$latest" version) || return 1
        if [[ $published != "$latest" ]]; then
            printf 'ERROR: GitHub latest %s is unavailable from npm for %s\n' "$latest" "$package" >&2
            return 1
        fi
        update_command=(npm install --global --prefix "$npm_prefix" "$package@$latest")
        return 0
    fi
    printf 'ERROR: cannot identify a supported install method for %s\n' "$cli" >&2
    return 1
}

print_command() {
    printf '%q' "$1"
    shift
    if (( $# )); then printf ' %q' "$@"; fi
    printf '\n'
}

# Bash arrays contain words, not nested argv; offsets retain command boundaries.
# https://www.gnu.org/software/bash/manual/html_node/Arrays.html
update_argv=() update_offsets=() update_lengths=() update_clis=()
queue_update() {
    update_clis+=("$1")
    shift
    update_offsets+=("${#update_argv[@]}")
    update_lengths+=("$#")
    update_argv+=("$@")
}
# gh returns release names, not the embedded CLI version:
# https://cli.github.com/manual/gh_release_view
extract_version() {
    local LC_ALL=C cli=$1 text=$2 pattern number='(0|[1-9][0-9]*)'
    case $cli in
        tmux) pattern="^(tmux )(${number}\\.${number}[a-z]?)$" ;;
        herdr) pattern="^(herdr |v)(${number}\\.${number}\\.${number})$" ;;
        magpie) pattern="^(magpie v?|v)(${number}\\.${number}\\.${number})$" ;;
        *) pattern='(^|[[:space:]])v?([0-9]+\.[0-9]+\.[0-9]+([-+][[:alnum:].+-]+)?)' ;;
    esac
    if [[ $text =~ $pattern ]]; then
        printf '%s' "${BASH_REMATCH[2]}"
    else
        return 1
    fi
}
exit_code=0
printf 'cli\tinstalled\ttested\tlatest\trepo\tresult\n'
clis=(codex claude pi)
if [[ $mode == check ]]; then clis+=(tmux herdr magpie); fi
for cli in "${clis[@]}"; do
    version_flag=--version
    case $cli in
        codex) repo=openai/codex ;;
        claude) repo=anthropics/claude-code ;;
        pi) repo=earendil-works/pi ;;
        tmux) repo=tmux/tmux; version_flag=-V ;;
        herdr) repo=herdrdev/herdr ;;
        magpie) repo=yetone/magpie ;;
    esac
    installed=missing
    output=''
    if command -v "$cli" >/dev/null; then
        if output=$("$cli" "$version_flag" 2>&1); then
            first_line=${output%%$'\n'*}
            if ! installed=$(extract_version "$cli" "$first_line"); then
                printf 'ERROR: %s %s output unrecognized: %s\n' "$cli" "$version_flag" "$output" >&2
                installed=error
                exit_code=2
            fi
        else
            printf 'ERROR: %s %s failed: %s\n' "$cli" "$version_flag" "$output" >&2
            installed=error
            exit_code=2
        fi
    fi
    tested=error
    if ! raw=$(tested_version "$cli") || ! tested=$(stable_version "$raw" "$cli"); then
        printf 'ERROR: %s tested version lookup failed\n' "$cli" >&2
        tested=error
        exit_code=2
    fi
    latest=error
    result=error
    if name=$(gh release view --repo "$repo" --json name --jq .name); then
        if raw=$(extract_version "$cli" "$name") && latest=$(stable_version "$raw" "$cli"); then
            if [[ $tested != error ]]; then
                result=covered
                if newer_than "$latest" "$tested"; then
                    result=newer
                    if (( exit_code == 0 )); then exit_code=1; fi
                fi
            fi
        else
            printf 'ERROR: %s latest release name unrecognized (%s)\n' "$cli" "$repo" >&2
            latest=error
            exit_code=2
        fi
    else
        printf 'ERROR: %s GitHub latest release lookup failed (%s)\n' "$cli" "$repo" >&2
        exit_code=2
    fi
    if [[ $installed == error || $tested == error || $latest == error ]]; then result=error; fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$cli" "$installed" "$tested" "$latest" "$repo" "$result"
    if [[ $mode != check ]]; then
        if [[ $installed == missing || $installed == error || $latest == error ]]; then
            printf 'ERROR: cannot plan an update for %s without installed/latest versions\n' "$cli" >&2
            exit_code=2
        elif detect_update "$cli" "$latest"; then
            printf '%s method: %s\n' "$cli" "$method"
            if (( ${#remove_command[@]} )); then
                print_command "${remove_command[@]}"
                queue_update "$cli" "${remove_command[@]}"
            fi
            print_command "${update_command[@]}"
            queue_update "$cli" "${update_command[@]}"
        else
            printf 'ERROR: %s update planning failed\n' "$cli" >&2
            exit_code=2
        fi
    fi
done
if [[ $mode == update ]]; then
    # No installation changes until all three release and method lookups succeed.
    if (( exit_code == 2 )); then exit 2; fi
    for i in "${!update_offsets[@]}"; do
        update_command=("${update_argv[@]:${update_offsets[i]}:${update_lengths[i]}}")
        if ! "${update_command[@]}"; then
            printf 'ERROR: %s update failed: ' "${update_clis[i]}" >&2
            print_command "${update_command[@]}" >&2
            exit 2
        fi
    done
fi
exit "$exit_code"
