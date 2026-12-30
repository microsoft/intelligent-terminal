# Shell Integration - non-invasive prompt and PS0 pre-execution wrapper for Bash
# Emits OSC 133 (command marks / exit code), OSC 9;9 (current working directory),
# OSC 9001 (shell identity), and root-scoped OSC 7501 (program status) in local
# Intelligent Terminal panes, and emits ONLY root-scoped OSC 7501 plus
# OSC 133;A / 133;B prompt boundaries in interactive SSH sessions.
#
# Requires Bash 4.4+ (for PS0). Compatible with Git Bash on Windows, WSL Bash,
# and remote Linux or macOS SSH sessions.
# Safe to source multiple times (idempotent) and safe under `set -u` / `set -f`.

# Wait for an interactive Bash 4.4+ shell before changing anything.
[ -n "${BASH_VERSION:-}" ] || return 0 2>/dev/null || exit 0
if [ "${BASH_VERSINFO[0]:-0}" -lt 4 ] || { [ "${BASH_VERSINFO[0]:-0}" -eq 4 ] && [ "${BASH_VERSINFO[1]:-0}" -lt 4 ]; }; then
    return 0 2>/dev/null || exit 0
fi
case "${-:-}" in
    *i*) ;;
    *) return 0 2>/dev/null || exit 0 ;;
esac

# Classify host context: SSH overrides a forwarded INTELLIGENT_TERMINAL marker.
__osc7501_initial_ssh=0
__osc7501_initial_local=0
if [ -n "${SSH_CONNECTION:-}${SSH_CLIENT:-}${SSH_TTY:-}" ]; then
    __osc7501_initial_ssh=1
elif [ "${INTELLIGENT_TERMINAL:-}" = "1" ]; then
    __osc7501_initial_local=1
else
    builtin unset __osc7501_initial_ssh __osc7501_initial_local
    return 0 2>/dev/null || exit 0
fi

# Skip piped or redirected invocations (e.g. ssh -T or scp) unless local testing opts in.
if [ "${OSC7501_SHELL_INTEGRATION_TEST:-}" != "1" ]; then
    if [ ! -t 0 ] || [ ! -t 2 ]; then
        builtin unset __osc7501_initial_ssh __osc7501_initial_local
        return 0 2>/dev/null || exit 0
    fi
fi

__osc7501_is_readonly_var() {
    local __osc7501_decl=""
    __osc7501_decl="$(builtin declare -p "${1:-}" 2>/dev/null)" || return 1
    case "$__osc7501_decl" in
        "declare -"*)
            local __osc7501_flags="${__osc7501_decl#declare -}"
            __osc7501_flags="${__osc7501_flags%% *}"
            case "$__osc7501_flags" in
                *r*) return 0 ;;
            esac
            ;;
    esac
    return 1
}

__osc7501_trim_pc_edges() {
    local text="${1:-}"
    while [ -n "$text" ]; do
        case "${text:0:1}" in
            ' '|$'\t'|$'\n') text="${text:1}" ;;
            *) break ;;
        esac
    done
    while [ -n "$text" ]; do
        case "${text: -1}" in
            ' '|$'\t'|$'\n') text="${text%?}" ;;
            *) break ;;
        esac
    done
    __osc7501_reply="$text"
}

__osc7501_strip_wrapper_token() {
    local cursor="${1:-}"
    local token="${2:-}"
    local out=""
    local passthrough=""
    while [ -n "$cursor" ]; do
        case "$cursor" in
            *"$token"*)
                local before="${cursor%%"$token"*}"
                local after="${cursor#*"$token"}"
                local full_before="${passthrough}${before}"
                local left_ok=0 right_ok=0
                if [ -z "$full_before" ]; then
                    left_ok=1
                else
                    case "${full_before: -1}" in
                        ' '|$'\t'|$'\n'|';') left_ok=1 ;;
                    esac
                fi
                if [ -z "$after" ]; then
                    right_ok=1
                else
                    case "${after:0:1}" in
                        ' '|$'\t'|$'\n'|';') right_ok=1 ;;
                    esac
                fi
                if (( ! left_ok || ! right_ok )); then
                    passthrough+="${before}${token}"
                    cursor="$after"
                    continue
                fi

                before="$full_before"
                passthrough=""
                while [ -n "$before" ]; do
                    case "${before: -1}" in
                        ' '|$'\t') before="${before%?}" ;;
                        *) break ;;
                    esac
                done
                case "$before" in
                    *';;') ;;
                    *';') before="${before%?}" ;;
                    *$'\n') before="${before%?}" ;;
                esac
                __osc7501_trim_pc_edges "$before"
                before="$__osc7501_reply"

                while [ -n "$after" ]; do
                    case "${after:0:1}" in
                        ' '|$'\t') after="${after:1}" ;;
                        *) break ;;
                    esac
                done
                case "$after" in
                    ';;'*) ;;
                    ';'*) after="${after:1}" ;;
                    $'\n'*) after="${after:1}" ;;
                esac
                __osc7501_trim_pc_edges "$after"
                after="$__osc7501_reply"

                if [ -n "$before" ]; then
                    [ -n "$out" ] && out+=$'\n'
                    out+="$before"
                fi
                cursor="$after"
                ;;
            *)
                __osc7501_trim_pc_edges "${passthrough}${cursor}"
                passthrough=""
                if [ -n "$__osc7501_reply" ]; then
                    [ -n "$out" ] && out+=$'\n'
                    out+="$__osc7501_reply"
                fi
                break
                ;;
        esac
    done
    if [ -n "$passthrough" ]; then
        __osc7501_trim_pc_edges "$passthrough"
        if [ -n "$__osc7501_reply" ]; then
            [ -n "$out" ] && out+=$'\n'
            out+="$__osc7501_reply"
        fi
    fi
    __osc7501_reply="$out"
}

__osc7501_split_entry_around_wrapper() {
    local entry="${1:-}"
    local wrapper="${2:-}"
    local cursor="$entry"
    local passthrough=""
    __osc7501_split_pre=""
    __osc7501_split_post=""
    __osc7501_split_found=0

    while [ -n "$cursor" ]; do
        case "$cursor" in
            *"$wrapper"*)
                local before="${cursor%%"$wrapper"*}"
                local after="${cursor#*"$wrapper"}"
                local full_before="${passthrough}${before}"
                local left_ok=0 right_ok=0
                if [ -z "$full_before" ]; then
                    left_ok=1
                else
                    case "${full_before: -1}" in
                        ' '|$'\t'|$'\n'|';') left_ok=1 ;;
                    esac
                fi
                if [ -z "$after" ]; then
                    right_ok=1
                else
                    case "${after:0:1}" in
                        ' '|$'\t'|$'\n'|';') right_ok=1 ;;
                    esac
                fi
                if (( ! left_ok || ! right_ok )); then
                    passthrough+="${before}${wrapper}"
                    cursor="$after"
                    continue
                fi

                __osc7501_split_found=1
                before="$full_before"
                while [ -n "$before" ]; do
                    case "${before: -1}" in
                        ' '|$'\t') before="${before%?}" ;;
                        *) break ;;
                    esac
                done
                case "$before" in
                    *';;') ;;
                    *';') before="${before%?}" ;;
                    *$'\n') before="${before%?}" ;;
                esac
                __osc7501_trim_pc_edges "$before"
                __osc7501_split_pre="$__osc7501_reply"

                while [ -n "$after" ]; do
                    case "${after:0:1}" in
                        ' '|$'\t') after="${after:1}" ;;
                        *) break ;;
                    esac
                done
                case "$after" in
                    ';;'*) ;;
                    ';'*) after="${after:1}" ;;
                    $'\n'*) after="${after:1}" ;;
                esac
                __osc7501_strip_wrapper_token "$after" "$wrapper"
                __osc7501_split_post="$__osc7501_reply"
                return 0
                ;;
            *)
                break
                ;;
        esac
    done

    __osc7501_trim_pc_edges "$entry"
    __osc7501_split_pre="$__osc7501_reply"
}

__osc7501_is_prompt_hook_reachable() {
    local __osc7501_entry=""
    local __osc7501_split_pre="" __osc7501_split_post="" __osc7501_split_found=0
    for __osc7501_entry in ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"}; do
        __osc7501_split_entry_around_wrapper "$__osc7501_entry" "__osc7501_prompt_command"
        (( __osc7501_split_found )) && return 0
        __osc7501_split_entry_around_wrapper "$__osc7501_entry" "__it_shellinteg_prompt"
        if (( __osc7501_split_found )); then
            __osc7501_split_entry_around_wrapper "${__IT_SHELLINTEG_USER_PC:-}" "__osc7501_prompt_command"
            (( __osc7501_split_found )) && return 0
        fi
    done
    return 1
}

# Re-arm if already loaded but a subsequent .bashrc pass overwrote PROMPT_COMMAND.
if [ -n "${__OSC7501_SHELL_INTEGRATION_INSTALLED:-}" ]; then
    __osc7501_hook_reachable=0
    __osc7501_is_prompt_hook_reachable && __osc7501_hook_reachable=1
    if (( __osc7501_hook_reachable )); then
        if shopt -q promptvars 2>/dev/null && ! __osc7501_is_readonly_var PS0; then
            case "${PS0:-}" in
                *"__osc7501_preexec_status"*) ;;
                *) PS0="${__OSC7501_PS0_SNIPPET}${PS0:-}" ;;
            esac
        fi
        builtin unset __osc7501_initial_ssh __osc7501_initial_local __osc7501_hook_reachable
        return 0 2>/dev/null || exit 0
    fi
    if ! shopt -q promptvars 2>/dev/null || \
       __osc7501_is_readonly_var PROMPT_COMMAND || \
       __osc7501_is_readonly_var PS0 || \
       __osc7501_is_readonly_var PS1; then
        if [ -n "${__OSC7501_PS0_SNIPPET:-}" ] && ! __osc7501_is_readonly_var PS0; then
            case "${PS0:-}" in
                *"$__OSC7501_PS0_SNIPPET"*) PS0="${PS0//"$__OSC7501_PS0_SNIPPET"/}" ;;
            esac
        fi
        builtin unset __osc7501_initial_ssh __osc7501_initial_local __osc7501_hook_reachable
        return 0 2>/dev/null || exit 0
    fi
    __OSC7501_IS_SSH="$__osc7501_initial_ssh"
    __OSC7501_IS_LOCAL_IT="$__osc7501_initial_local"
    __OSC7501_ACTIVE_EXPOSED=0
    __OSC7501_PS0_STRIPPED_FOR_PROMPTVARS=0
    __OSC7501_COMMAND_RAN=0
    __OSC7501_START_SECONDS=0
    __OSC7501_START_MILLISECONDS=0
    __OSC7501_FIRST_PS0_HISTORY=0
    __OSC7501_PS0_HISTORY=0
    __OSC7501_PREVIOUS_EXIT_CODE=0
    __OSC7501_USER_PROMPT_COMMANDS=()
    for __osc7501_entry in ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"}; do
        __osc7501_strip_wrapper_token "$__osc7501_entry" "__osc7501_prompt_command"
        [ -z "$__osc7501_reply" ] && continue
        __OSC7501_USER_PROMPT_COMMANDS+=("$__osc7501_reply")
    done
    case "${PS0:-}" in
        *"__osc7501_preexec_status"*) ;;
        *) PS0="${__OSC7501_PS0_SNIPPET}${PS0:-}" ;;
    esac
    builtin unset PROMPT_COMMAND
    PROMPT_COMMAND=__osc7501_prompt_command
    builtin unset __osc7501_initial_ssh __osc7501_initial_local __osc7501_hook_reachable __osc7501_entry
    return 0 2>/dev/null || exit 0
fi

# Skip installation cleanly if promptvars is disabled or the host profile locked hooks.
if ! shopt -q promptvars 2>/dev/null; then
    builtin unset __osc7501_initial_ssh __osc7501_initial_local
    builtin unset -f __osc7501_is_readonly_var __osc7501_trim_pc_edges __osc7501_strip_wrapper_token __osc7501_split_entry_around_wrapper __osc7501_is_prompt_hook_reachable
    return 0 2>/dev/null || exit 0
fi

if __osc7501_is_readonly_var PROMPT_COMMAND || __osc7501_is_readonly_var PS0 || __osc7501_is_readonly_var PS1; then
    builtin unset __osc7501_initial_ssh __osc7501_initial_local
    builtin unset -f __osc7501_is_readonly_var __osc7501_trim_pc_edges __osc7501_strip_wrapper_token __osc7501_split_entry_around_wrapper __osc7501_is_prompt_hook_reachable
    return 0 2>/dev/null || exit 0
fi

__osc7501_has_control_bytes() {
    local LC_ALL=C
    case "${1:-}" in
        *[$'\001'-$'\037'$'\177']* | *$'\302'[$'\200'-$'\237']* ) return 0 ;;
    esac
    return 1
}

__osc7501_is_ascii_digits() {
    local LC_ALL=C
    case "${1:-}" in
        ''|*[!0-9]*) return 1 ;;
        *) return 0 ;;
    esac
}

__osc7501_is_identifier() {
    local LC_ALL=C
    local value="${1:-}"
    case "$value" in
        [A-Za-z_]*)
            case "${value:1}" in
                *[!A-Za-z0-9_]*) return 1 ;;
                *) return 0 ;;
            esac
            ;;
        *) return 1 ;;
    esac
}

__osc7501_is_assignment_word() {
    case "${1:-}" in
        *=*) __osc7501_is_identifier "${1%%=*}" ;;
        *) return 1 ;;
    esac
}

__osc7501_is_exec_flags() {
    local LC_ALL=C
    local arg="${1:-}"
    [ "${#arg}" -ge 2 ] || return 1
    [ "${arg:0:1}" = "-" ] || return 1
    case "${arg:1}" in
        *[!cl]*) return 1 ;;
        *) return 0 ;;
    esac
}

__osc7501_is_flag_cluster() {
    local LC_ALL=C
    local arg="${1:-}"
    [ "${#arg}" -ge 2 ] || return 1
    [ "${arg:0:1}" = "-" ] || return 1
    case "${arg:1}" in
        *[!A-Za-z]*) return 1 ;;
        *) return 0 ;;
    esac
}

__osc7501_is_nice_option() {
    local LC_ALL=C
    local arg="${1:-}"
    case "$arg" in
        --adjustment=*) return 0 ;;
        -n?*)
            case "${arg:2}" in
                *[!0-9-]*) return 1 ;;
                *) return 0 ;;
            esac
            ;;
        -?*) __osc7501_is_ascii_digits "${arg:1}" ;;
        *) return 1 ;;
    esac
}

__osc7501_is_assignment_lhs() {
    local lhs="${1:-}"
    local prefix_had_quote="${2:-0}"
    lhs="${lhs%+}"
    (( prefix_had_quote )) && return 1
    if __osc7501_is_identifier "$lhs"; then
        return 0
    fi
    case "$lhs" in
        *'['*']')
            __osc7501_is_identifier "${lhs%%\[*}" && return 0
            ;;
    esac
    return 1
}

__osc7501_normalize_pwsh_switch() {
    local LC_ALL=C
    local normalized="${1:-}"
    local is_pwsh="${2:-0}"
    case "$normalized" in
        /[A-Za-z?]*) normalized="-${normalized:1}" ;;
    esac
    if (( is_pwsh )); then
        case "$normalized" in
            --[A-Za-z]*) normalized="-${normalized:2}" ;;
        esac
    fi
    __osc7501_reply="$normalized"
}

__osc7501_is_safe_subcommand() {
    local LC_ALL=C
    local arg="${1:-}"
    case "$arg" in
        --[A-Za-z]*)
            (( ${#arg} <= 26 )) || return 1
            case "${arg:2}" in
                *[!A-Za-z0-9-]*) return 1 ;;
                *) return 0 ;;
            esac
            ;;
        [A-Za-z0-9]*)
            (( ${#arg} <= 24 )) || return 1
            case "$arg" in
                *[!A-Za-z0-9._-]*) return 1 ;;
                *) return 0 ;;
            esac
            ;;
        *) return 1 ;;
    esac
}

__OSC7501_SHELL_INTEGRATION_INSTALLED=1
__OSC7501_IS_SSH="$__osc7501_initial_ssh"
__OSC7501_IS_LOCAL_IT="$__osc7501_initial_local"
builtin unset __osc7501_initial_ssh __osc7501_initial_local

__OSC7501_ESCAPE=$'\033'
__OSC7501_BELL=$'\007'
__OSC7501_PROMPT_SUFFIX="\[${__OSC7501_ESCAPE}]133;B${__OSC7501_BELL}\]"
__OSC7501_ANCHOR='x'
__OSC7501_PROMPT_INITIALIZED=0
__OSC7501_ACTIVE_EXPOSED=0
__OSC7501_PS0_STRIPPED_FOR_PROMPTVARS=0
__OSC7501_COMMAND_RAN=0
__OSC7501_START_SECONDS=0
__OSC7501_START_MILLISECONDS=0
__OSC7501_FIRST_PS0_HISTORY=0
__OSC7501_PS0_HISTORY=0
__OSC7501_PREVIOUS_HISTORY="${HISTCMD:-0}"
__OSC7501_PREVIOUS_EXIT_CODE=0
__osc7501_reply=""

# Snapshot existing PROMPT_COMMAND entries safely under set -u (Bash 3.2..5.3).
__OSC7501_USER_PROMPT_COMMANDS=()
for __osc7501_prompt_entry in ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"}; do
    [ -z "$__osc7501_prompt_entry" ] && continue
    __OSC7501_USER_PROMPT_COMMANDS+=("$__osc7501_prompt_entry")
done
builtin unset __osc7501_prompt_entry

# Sanitize untrusted display text to valid RFC 3629 UTF-8 without control
# characters or bidirectional controls, collapse ASCII whitespace, and truncate
# to at most max_bytes bytes without splitting a multi-byte UTF-8 sequence.
# Result is stored in __osc7501_reply so user REPLY is never overwritten.
__osc7501_sanitize_and_truncate() {
    local LC_ALL=C
    local text="${1:-}"
    local max_bytes="${2:-64}"
    local total_bytes=${#text}
    local index=0
    local out=""
    local out_bytes=0
    local pending_space=0
    local byte_value=0 byte_two=0 byte_three=0 byte_four=0
    local codepoint=0 sequence_length=0 chunk=""

    while (( index < total_bytes )); do
        builtin printf -v byte_value '%d' "'${text:index:1}" 2>/dev/null || byte_value=0
        (( byte_value < 0 )) && (( byte_value += 256 ))

        if (( byte_value == 32 || byte_value == 9 || byte_value == 10 || byte_value == 13 )); then
            if (( out_bytes > 0 )); then
                pending_space=1
            fi
            (( index += 1 ))
            continue
        fi

        if (( byte_value < 32 || byte_value == 127 )); then
            (( index += 1 ))
            continue
        fi

        if (( byte_value < 128 )); then
            sequence_length=1
            chunk="${text:index:1}"
        elif (( byte_value >= 194 && byte_value <= 223 )); then
            if (( index + 1 >= total_bytes )); then
                (( index += 1 ))
                continue
            fi
            builtin printf -v byte_two '%d' "'${text:index+1:1}" 2>/dev/null || byte_two=0
            (( byte_two < 0 )) && (( byte_two += 256 ))
            if (( (byte_two & 192) != 128 )); then
                (( index += 1 ))
                continue
            fi
            codepoint=$(( ((byte_value & 31) << 6) | (byte_two & 63) ))
            # Drop C1 controls (U+0080..U+009F).
            if (( codepoint >= 128 && codepoint <= 159 )); then
                (( index += 2 ))
                continue
            fi
            # Drop Arabic Letter Mark (U+061C).
            if (( codepoint == 1564 )); then
                (( index += 2 ))
                continue
            fi
            sequence_length=2
            chunk="${text:index:2}"
        elif (( byte_value >= 224 && byte_value <= 239 )); then
            if (( index + 2 >= total_bytes )); then
                (( index += 1 ))
                continue
            fi
            builtin printf -v byte_two '%d' "'${text:index+1:1}" 2>/dev/null || byte_two=0
            builtin printf -v byte_three '%d' "'${text:index+2:1}" 2>/dev/null || byte_three=0
            (( byte_two < 0 )) && (( byte_two += 256 ))
            (( byte_three < 0 )) && (( byte_three += 256 ))
            if (( (byte_two & 192) != 128 || (byte_three & 192) != 128 )); then
                (( index += 1 ))
                continue
            fi
            # Reject overlong (E0 80..9F) and UTF-16 surrogates (ED A0..BF).
            if (( (byte_value == 224 && byte_two < 160) || (byte_value == 237 && byte_two >= 160) )); then
                (( index += 1 ))
                continue
            fi
            codepoint=$(( ((byte_value & 15) << 12) | ((byte_two & 63) << 6) | (byte_three & 63) ))
            # Drop bidirectional direction/isolate controls (U+200E, U+200F, U+202A..U+202E, U+2066..U+2069).
            if (( codepoint == 8206 || codepoint == 8207 || (codepoint >= 8234 && codepoint <= 8238) || (codepoint >= 8294 && codepoint <= 8297) )); then
                (( index += 3 ))
                continue
            fi
            sequence_length=3
            chunk="${text:index:3}"
        elif (( byte_value >= 240 && byte_value <= 244 )); then
            if (( index + 3 >= total_bytes )); then
                (( index += 1 ))
                continue
            fi
            builtin printf -v byte_two '%d' "'${text:index+1:1}" 2>/dev/null || byte_two=0
            builtin printf -v byte_three '%d' "'${text:index+2:1}" 2>/dev/null || byte_three=0
            builtin printf -v byte_four '%d' "'${text:index+3:1}" 2>/dev/null || byte_four=0
            (( byte_two < 0 )) && (( byte_two += 256 ))
            (( byte_three < 0 )) && (( byte_three += 256 ))
            (( byte_four < 0 )) && (( byte_four += 256 ))
            if (( (byte_two & 192) != 128 || (byte_three & 192) != 128 || (byte_four & 192) != 128 )); then
                (( index += 1 ))
                continue
            fi
            # Reject overlong (F0 80..8F) and out-of-range (F4 90..BF).
            if (( (byte_value == 240 && byte_two < 144) || (byte_value == 244 && byte_two > 143) )); then
                (( index += 1 ))
                continue
            fi
            sequence_length=4
            chunk="${text:index:4}"
        else
            (( index += 1 ))
            continue
        fi

        if (( max_bytes > 0 )); then
            local needed_bytes=$sequence_length
            (( pending_space )) && (( needed_bytes += 1 ))
            if (( out_bytes + needed_bytes > max_bytes )); then
                break
            fi
        fi

        if (( pending_space )); then
            out+=" "
            (( out_bytes += 1 ))
            pending_space=0
        fi
        out+="$chunk"
        (( out_bytes += sequence_length ))
        (( index += sequence_length ))
    done

    __osc7501_reply="$out"
}

# Pure-Bash RFC 4648 Base64 encoder (zero external forks). Result in __osc7501_reply.
__osc7501_encode_base64() {
    local LC_ALL=C
    local input="${1:-}"
    local table="ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    local total_bytes=${#input}
    local index=0
    local out=""
    local byte_zero=0 byte_one=0 byte_two=0 combined=0

    while (( index < total_bytes )); do
        builtin printf -v byte_zero '%d' "'${input:index:1}" 2>/dev/null || byte_zero=0
        (( byte_zero < 0 )) && (( byte_zero += 256 ))

        if (( index + 1 < total_bytes )); then
            builtin printf -v byte_one '%d' "'${input:index+1:1}" 2>/dev/null || byte_one=0
            (( byte_one < 0 )) && (( byte_one += 256 ))
        else
            byte_one=0
        fi

        if (( index + 2 < total_bytes )); then
            builtin printf -v byte_two '%d' "'${input:index+2:1}" 2>/dev/null || byte_two=0
            (( byte_two < 0 )) && (( byte_two += 256 ))
        else
            byte_two=0
        fi

        combined=$(( (byte_zero << 16) | (byte_one << 8) | byte_two ))
        out+="${table:(combined >> 18) & 63:1}${table:(combined >> 12) & 63:1}"
        if (( index + 1 < total_bytes )); then
            out+="${table:(combined >> 6) & 63:1}"
        else
            out+="="
        fi
        if (( index + 2 < total_bytes )); then
            out+="${table:combined & 63:1}"
        else
            out+="="
        fi
        (( index += 3 ))
    done

    __osc7501_reply="$out"
}

__osc7501_encode_status_message() {
    __osc7501_sanitize_and_truncate "${1:-}" 0
    if [ -z "$__osc7501_reply" ]; then
        __osc7501_reply=""
        return
    fi
    __osc7501_encode_base64 "$__osc7501_reply"
}

__osc7501_get_minimum_done_seconds() {
    local raw="${OSC7501_MIN_DONE_SECONDS:-}"
    if __osc7501_is_ascii_digits "$raw"; then
        __osc7501_reply=$((10#$raw))
        return
    fi
    __osc7501_reply=2
}

__osc7501_get_current_milliseconds() {
    if [ -n "${EPOCHREALTIME:-}" ]; then
        local now_value="$EPOCHREALTIME"
        local whole_part="${now_value%[.,]*}"
        local fraction_part="${now_value#*[.,]}"
        __osc7501_reply=$(( 10#${whole_part:-0} * 1000 + 10#${fraction_part:-0} / 1000 ))
        return
    fi
    __osc7501_reply=$(( ${SECONDS:-0} * 1000 ))
}

__osc7501_extract_leaf_name() {
    local candidate="${1:-}"
    local trimmed=""
    while [[ "$candidate" == */ || "$candidate" == *\\ ]]; do
        trimmed="${candidate%?}"
        [ -z "$trimmed" ] && break
        candidate="$trimmed"
    done
    candidate="${candidate##*/}"
    candidate="${candidate##*\\}"
    __osc7501_reply="$candidate"
}

__osc7501_strip_windows_extension() {
    local lower="${1:-}"
    case "$lower" in
        *.exe|*.cmd|*.bat)
            __osc7501_reply="${lower%.*}"
            return
            ;;
    esac
    __osc7501_reply="$lower"
}

__osc7501_is_option_prefix() {
    local option="${1:-}"
    local full_name="${2:-}"
    full_name="${full_name,,}"
    local min_length="${3:-1}"
    local option_length=${#option}
    local full_length=${#full_name}
    (( option_length >= min_length && option_length <= full_length )) || return 1
    [ "${full_name:0:option_length}" = "$option" ]
}

# Parse GNU env -S/--split-string value into __osc7501_split_tokens array.
__osc7501_split_env_string() {
    local LC_ALL=C
    local text="${1:-}"
    local length=${#text}
    (( length > 1536 )) && { __osc7501_split_tokens=(); return; }
    local index=0
    local in_single=0
    local in_double=0
    local has_token=0
    local current=""
    local char="" next_char=""

    __osc7501_split_tokens=()

    while (( index < length )); do
        char="${text:index:1}"
        if (( in_single )); then
            if [ "$char" = "'" ]; then
                in_single=0
            elif [ "$char" = '\' ] && (( index + 1 < length )); then
                next_char="${text:index+1:1}"
                if [ "$next_char" = "'" ] || [ "$next_char" = '\' ]; then
                    current+="$next_char"
                    (( index += 1 ))
                else
                    current+="$char"
                fi
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi
        if (( in_double )); then
            if [ "$char" = '"' ]; then
                in_double=0
            elif [ "$char" = '\' ] && (( index + 1 < length )); then
                next_char="${text:index+1:1}"
                case "$next_char" in
                    '_') current+=" "; (( index += 1 )) ;;
                    'c') index=$length; break ;;
                    'f') current+=$'\f'; (( index += 1 )) ;;
                    'n') current+=$'\n'; (( index += 1 )) ;;
                    'r') current+=$'\r'; (( index += 1 )) ;;
                    't') current+=$'\t'; (( index += 1 )) ;;
                    'v') current+=$'\v'; (( index += 1 )) ;;
                    '"'|'\'|'$'|'`'|'#'|"'") current+="$next_char"; (( index += 1 )) ;;
                    $'\n') (( index += 1 )) ;;
                    $'\r')
                        if (( index + 2 < length )) && [ "${text:index+2:1}" = $'\n' ]; then
                            (( index += 2 ))
                        else
                            current+="$char"
                        fi
                        ;;
                    *) current+="$char" ;;
                esac
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi

        if [ "$char" = '\' ] && (( index + 1 < length )); then
            next_char="${text:index+1:1}"
            case "$next_char" in
                '_')
                    if (( has_token )); then
                        __osc7501_split_tokens+=("$current")
                        current=""
                        has_token=0
                    fi
                    (( index += 2 ))
                    continue
                    ;;
                'c')
                    index=$length
                    break
                    ;;
                'f') has_token=1; current+=$'\f'; (( index += 2 )); continue ;;
                'n') has_token=1; current+=$'\n'; (( index += 2 )); continue ;;
                'r') has_token=1; current+=$'\r'; (( index += 2 )); continue ;;
                't') has_token=1; current+=$'\t'; (( index += 2 )); continue ;;
                'v') has_token=1; current+=$'\v'; (( index += 2 )); continue ;;
                $'\n') (( index += 2 )); continue ;;
                $'\r')
                    if (( index + 2 < length )) && [ "${text:index+2:1}" = $'\n' ]; then
                        (( index += 3 ))
                        continue
                    fi
                    ;;
            esac
            has_token=1
            current+="$next_char"
            (( index += 2 ))
            continue
        fi

        if [ "$char" = "'" ]; then
            in_single=1
            has_token=1
            (( index += 1 ))
            continue
        fi
        if [ "$char" = '"' ]; then
            in_double=1
            has_token=1
            (( index += 1 ))
            continue
        fi
        if [ "$char" = '#' ] && (( ! has_token )); then
            break
        fi
        case "$char" in
            ' '|$'\t'|$'\r'|$'\n'|$'\v'|$'\f')
                if (( has_token )); then
                    __osc7501_split_tokens+=("$current")
                    current=""
                    has_token=0
                fi
                (( index += 1 ))
                continue
                ;;
        esac
        has_token=1
        current+="$char"
        (( index += 1 ))
    done

    if (( has_token )); then
        __osc7501_split_tokens+=("$current")
    fi
}

# Check single metacharacter-free command strings passed to `bash -ic`/`bash -lc`
# (for example `TERM="xterm-256color" "exec" "-a" editor vim`). Rejects compound
# shells, pipes, redirections, command substitution, and line continuations.
__osc7501_is_simple_interactive_string() {
    local command_string="${1:-}"
    local depth="${2:-0}"
    [ -z "$command_string" ] && return 1
    (( ${#command_string} > 1024 || depth > 4 )) && return 1
    case "$command_string" in
        *[';|&<>()$`\#'$'\r\n']* ) return 1 ;;
    esac

    local -a words=()
    local -a assignment_flags=()
    local length=${#command_string}
    local index=0
    local current=""
    local has_token=0
    local prefix_had_quote=0
    local saw_subscript=0
    local saw_unquoted_equals=0
    local is_assignment=0
    local in_single=0
    local in_double=0
    local char=""

    while (( index < length )); do
        char="${command_string:index:1}"
        if (( in_single )); then
            if [ "$char" = "'" ]; then
                in_single=0
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi
        if (( in_double )); then
            if [ "$char" = '"' ]; then
                in_double=0
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi
        if [ "$char" = "'" ]; then
            in_single=1
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            (( index += 1 ))
            continue
        fi
        if [ "$char" = '"' ]; then
            in_double=1
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            (( index += 1 ))
            continue
        fi
        if [ "$char" = ' ' ] || [ "$char" = $'\t' ]; then
            if (( has_token )); then
                words+=("$current")
                assignment_flags+=("$is_assignment")
                current=""
                has_token=0
                prefix_had_quote=0
                saw_subscript=0
                saw_unquoted_equals=0
                is_assignment=0
            fi
            (( index += 1 ))
            continue
        fi
        if [ "$char" = '[' ] && (( ! saw_unquoted_equals )) && (( ! saw_subscript )); then
            saw_subscript=1
        fi
        if [ "$char" = '=' ] && (( ! saw_unquoted_equals )); then
            saw_unquoted_equals=1
            if __osc7501_is_assignment_lhs "$current" "$prefix_had_quote"; then
                is_assignment=1
            fi
        fi
        has_token=1
        current+="$char"
        (( index += 1 ))
    done

    (( in_single || in_double )) && return 1
    if (( has_token )); then
        words+=("$current")
        assignment_flags+=("$is_assignment")
    fi

    local position=0
    local count=${#words[@]}
    while (( position < count && assignment_flags[position] == 1 )); do
        (( position += 1 ))
    done

    # Bash resolves `exec` and its options after quote removal.
    if (( position < count )) && [ "${words[position]}" = "exec" ]; then
        (( position += 1 ))
        while (( position < count )); do
            if [ "${words[position]}" = "--" ]; then
                (( position += 1 ))
                break
            fi
            if [ "${words[position]}" = "-a" ]; then
                (( position += 2 ))
                continue
            fi
            if __osc7501_is_exec_flags "${words[position]}"; then
                (( position += 1 ))
                continue
            fi
            break
        done
    fi

    (( position >= count )) && return 1
    local target="${words[position]}"
    [ -z "$target" ] && return 1

    local -a tail_args=()
    local arg_index=$(( position + 1 ))
    while (( arg_index < count )); do
        tail_args+=("${words[arg_index]}")
        (( arg_index += 1 ))
    done

    __osc7501_is_interactive_invocation 0 "$(( depth + 1 ))" "$target" ${tail_args[@]+"${tail_args[@]}"}
}

__osc7501_is_interactive_name() {
    local name="${1:-}"
    case "$name" in
        copilot|claude|gemini|codex|opencode|agy|pi|crush|\
        vim|nvim|vi|view|vimdiff|nano|emacs|helix|hx|micro|\
        less|more|man|info|ssh|sftp|telnet|tmux|screen|\
        top|htop|btop|watch|tig|lazygit|fzf|mc|ranger|fg)
            return 0
            ;;
    esac

    # Support user-provided interactive names as a Bash array or colon/space list.
    __osc7501_match_interactive_entry() {
        local IFS=$': \t\r\n'
        local item="" leaf="" lower=""
        for item in ${1:-}; do
            [ -z "$item" ] && continue
            __osc7501_extract_leaf_name "$item"
            leaf="$__osc7501_reply"
            __osc7501_strip_windows_extension "${leaf,,}"
            lower="$__osc7501_reply"
            [ "$lower" = "${2:-}" ] && return 0
        done
        return 1
    }

    local entry=""
    for entry in ${OSC7501_INTERACTIVE_COMMANDS[@]+"${OSC7501_INTERACTIVE_COMMANDS[@]}"}; do
        __osc7501_match_interactive_entry "$entry" "$name" && return 0
    done
    return 1
}

# Usage: __osc7501_is_interactive_invocation <has_stdin_input> <depth> <command> [args...]
__osc7501_is_interactive_invocation() {
    local has_piped_input="${1:-0}"
    local depth="${2:-0}"
    local command_name="${3:-}"
    shift 3 2>/dev/null || return 1
    (( depth > 4 )) && return 1
    [ -z "$command_name" ] && return 1

    __osc7501_extract_leaf_name "$command_name"
    local base_name="$__osc7501_reply"
    [ -z "$base_name" ] && return 1
    __osc7501_strip_windows_extension "${base_name,,}"
    local lower_name="$__osc7501_reply"

    if __osc7501_is_interactive_name "$lower_name"; then
        return 0
    fi

    local -a args=("$@")
    local count=${#args[@]}
    local index=0
    local arg=""

    case "$lower_name" in
        command)
            while (( index < count )); do
                arg="${args[index]}"
                case "$arg" in
                    -v|-V) return 1 ;;
                    -p) (( index += 1 )) ;;
                    --) (( index += 1 )); break ;;
                    -*) return 1 ;;
                    *) break ;;
                esac
            done
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        builtin|nohup)
            [ "${args[0]:-}" = "--" ] && index=1
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        exec)
            while (( index < count )); do
                arg="${args[index]}"
                if [ "$arg" = "--" ]; then
                    (( index += 1 ))
                    break
                elif [ "$arg" = "-a" ]; then
                    (( index += 2 ))
                elif __osc7501_is_exec_flags "$arg"; then
                    (( index += 1 ))
                elif [[ "$arg" == -* ]]; then
                    return 1
                else
                    break
                fi
            done
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        time)
            while (( index < count )); do
                arg="${args[index]}"
                if [ "$arg" = "--" ]; then
                    (( index += 1 ))
                    break
                elif [ "$arg" = "-p" ]; then
                    (( index += 1 ))
                else
                    break
                fi
            done
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        nice)
            while (( index < count )); do
                arg="${args[index]}"
                if [ "$arg" = "--" ]; then
                    (( index += 1 ))
                    break
                elif [ "$arg" = "-n" ] || [ "$arg" = "--adjustment" ]; then
                    (( index += 2 ))
                elif __osc7501_is_nice_option "$arg"; then
                    (( index += 1 ))
                else
                    break
                fi
            done
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        timeout)
            while (( index < count )); do
                arg="${args[index]}"
                case "$arg" in
                    --) (( index += 1 )); break ;;
                    -k|-s|--kill-after|--signal) (( index += 2 )) ;;
                    --kill-after=*|--signal=*|--preserve-status|--foreground|-v|--verbose) (( index += 1 )) ;;
                    -*) (( index += 1 )) ;;
                    *) break ;;
                esac
            done
            # Consume timeout duration token before inner command.
            (( index += 1 ))
            (( index >= count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        sudo)
            local sudo_shell=0
            while (( index < count )); do
                arg="${args[index]}"
                case "$arg" in
                    --) (( index += 1 )); break ;;
                    -e|-K|-k|-l|-V|-v|--edit|--help|--list|--version) return 1 ;;
                    --login|--shell) sudo_shell=1; (( index += 1 )) ;;
                    --chroot|--chdir|--close-from|--group|--host|--prompt|--role|--type|--other-user|--user)
                        (( index += 2 ))
                        ;;
                    --*=*) (( index += 1 )) ;;
                    -[A-Za-z]*)
                        local chars="${arg:1}"
                        local char_index=0
                        local consume_next=0
                        while (( char_index < ${#chars} )); do
                            local flag="${chars:char_index:1}"
                            case "$flag" in
                                e|K|k|l|V|v) return 1 ;;
                                i|s) sudo_shell=1 ;;
                                C|D|g|h|p|r|R|t|T|U|u)
                                    (( char_index + 1 >= ${#chars} )) && consume_next=1
                                    break
                                    ;;
                            esac
                            (( char_index += 1 ))
                        done
                        if (( consume_next )); then
                            (( index += 2 ))
                        else
                            (( index += 1 ))
                        fi
                        ;;
                    -*) (( index += 1 )) ;;
                    *)
                        if __osc7501_is_assignment_word "$arg"; then
                            (( index += 1 ))
                        else
                            break
                        fi
                        ;;
                esac
            done
            while (( index < count )) && __osc7501_is_assignment_word "${args[index]}"; do
                (( index += 1 ))
            done
            if (( index >= count )); then
                (( sudo_shell )) && return 0
                return 1
            fi
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index]}" "${args[@]:index+1}"
            return $?
            ;;
        env)
            local -a prefix_tokens=()
            while (( index < count )); do
                arg="${args[index]}"
                if [ "$arg" = "-" ] || [ "$arg" = "--" ]; then
                    (( index += 1 ))
                    break
                fi
                case "$arg" in
                    --help|--version) return 1 ;;
                    -u|-C|--unset|--chdir)
                        (( index += 2 ))
                        continue
                        ;;
                    --unset=*|--chdir=*|--argv0=*|--default-signal=*|--ignore-signal=*|--block-signal=*)
                        (( index += 1 ))
                        continue
                        ;;
                    --default-signal|--ignore-signal|--block-signal)
                        (( index += 1 ))
                        continue
                        ;;
                    -S|--split-string)
                        if (( index + 1 < count )); then
                            __osc7501_split_env_string "${args[index+1]}"
                            if (( ${#__osc7501_split_tokens[@]} > 0 )); then
                                prefix_tokens+=("${__osc7501_split_tokens[@]}")
                            fi
                        fi
                        (( index += 2 ))
                        continue
                        ;;
                    -S*)
                        __osc7501_split_env_string "${arg:2}"
                        if (( ${#__osc7501_split_tokens[@]} > 0 )); then
                            prefix_tokens+=("${__osc7501_split_tokens[@]}")
                        fi
                        (( index += 1 ))
                        continue
                        ;;
                    --split-string=*)
                        __osc7501_split_env_string "${arg#--split-string=}"
                        if (( ${#__osc7501_split_tokens[@]} > 0 )); then
                            prefix_tokens+=("${__osc7501_split_tokens[@]}")
                        fi
                        (( index += 1 ))
                        continue
                        ;;
                    -*)
                        (( index += 1 ))
                        continue
                        ;;
                    *)
                        if __osc7501_is_assignment_word "$arg"; then
                            (( index += 1 ))
                            continue
                        fi
                        break
                        ;;
                esac
            done

            local -a combined=()
            if (( ${#prefix_tokens[@]} > 0 )); then
                combined+=("${prefix_tokens[@]}")
            fi
            while (( index < count )); do
                combined+=("${args[index]}")
                (( index += 1 ))
            done

            local combined_index=0
            local combined_count=${#combined[@]}
            while (( combined_index < combined_count )); do
                arg="${combined[combined_index]}"
                if [ "$arg" = "-" ] || [ "$arg" = "--" ]; then
                    (( combined_index += 1 ))
                    break
                elif [ "$arg" = "-u" ] || [ "$arg" = "-C" ] || [ "$arg" = "--unset" ] || [ "$arg" = "--chdir" ]; then
                    (( combined_index += 2 ))
                    continue
                elif [[ "$arg" == -* ]]; then
                    (( combined_index += 1 ))
                    continue
                elif __osc7501_is_assignment_word "$arg"; then
                    (( combined_index += 1 ))
                    continue
                fi
                break
            done
            (( combined_index >= combined_count )) && return 1
            __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${combined[combined_index]}" "${combined[@]:combined_index+1}"
            return $?
            ;;
        su)
            (( has_piped_input )) && return 1
            while (( index < count )); do
                arg="${args[index]}"
                case "$arg" in
                    -c|--command)
                        if (( index + 1 < count )); then
                            __osc7501_is_simple_interactive_string "${args[index+1]}" "$(( depth + 1 ))"
                            return $?
                        fi
                        return 1
                        ;;
                    --command=*)
                        __osc7501_is_simple_interactive_string "${arg#--command=}" "$(( depth + 1 ))"
                        return $?
                        ;;
                    -s|-g|-G|--shell|--group)
                        (( index += 2 ))
                        continue
                        ;;
                esac
                (( index += 1 ))
            done
            return 0
            ;;
        bash|sh|zsh|dash|ksh|fish)
            (( has_piped_input )) && return 1
            local saw_command=0
            local command_string=""
            local has_command_string=0
            local saw_explicit_interactive=0
            local saw_read_stdin=0
            local has_positional_script=0

            while (( index < count )); do
                arg="${args[index]}"
                if [ "$arg" = "--" ]; then
                    (( index += 1 ))
                    if (( index < count )); then
                        if (( saw_command )) && (( ! has_command_string )); then
                            command_string="${args[index]}"
                            has_command_string=1
                        fi
                        has_positional_script=1
                    fi
                    break
                fi
                if [ "$arg" = "-" ]; then
                    saw_read_stdin=1
                    break
                fi
                if [ "$arg" = "-h" ] || [ "$arg" = "--help" ] || [ "$arg" = "--version" ]; then
                    return 1
                fi
                if [ "$lower_name" = "bash" ] && [ "$arg" = "--dump-strings" ]; then
                    return 1
                fi
                if [ "$arg" = "-c" ] || [ "$arg" = "--command" ]; then
                    saw_command=1
                    if [ "$lower_name" = "fish" ]; then
                        (( index + 1 >= count )) && return 1
                        command_string="${args[index+1]}"
                        has_command_string=1
                        (( index += 2 ))
                        continue
                    fi
                    (( index += 1 ))
                    continue
                fi
                if [[ "$arg" == --command=* ]]; then
                    saw_command=1
                    command_string="${arg#--command=}"
                    has_command_string=1
                    (( index += 1 ))
                    continue
                fi
                if [ "$arg" = "-i" ] || [ "$arg" = "--interactive" ]; then
                    saw_explicit_interactive=1
                    (( index += 1 ))
                    continue
                fi
                if [ "$arg" = "-s" ]; then
                    saw_read_stdin=1
                    (( index += 1 ))
                    continue
                fi
                if { [ "$lower_name" = "bash" ] || [ "$lower_name" = "sh" ]; } && { [ "$arg" = "--rcfile" ] || [ "$arg" = "--init-file" ]; }; then
                    (( index += 2 ))
                    continue
                fi
                local is_two_arg_opt=0
                case "$arg" in
                    -o|+o|-O|+O) is_two_arg_opt=1 ;;
                    -C|-d|-f|-p|--init-command|--debug|--features|--profile)
                        [ "$lower_name" = "fish" ] && is_two_arg_opt=1
                        ;;
                esac
                if (( is_two_arg_opt )); then
                    (( index += 2 ))
                    continue
                fi
                if __osc7501_is_flag_cluster "$arg"; then
                    local chars="${arg:1}"
                    local char_index=0
                    local consume_next=0
                    local fish_consumed_command=0
                    while (( char_index < ${#chars} )); do
                        local flag="${chars:char_index:1}"
                        if [ "$lower_name" = "fish" ] && { [ "$flag" = "h" ] || [ "$flag" = "v" ] || [ "$flag" = "n" ]; }; then
                            return 1
                        fi
                        if [ "$lower_name" = "bash" ] && [ "$flag" = "D" ]; then
                            return 1
                        fi
                        if [ "$flag" = "c" ]; then
                            saw_command=1
                            if [ "$lower_name" = "fish" ]; then
                                if (( char_index + 1 < ${#chars} )); then
                                    command_string="${chars:char_index+1}"
                                    has_command_string=1
                                else
                                    consume_next=1
                                    fish_consumed_command=1
                                fi
                                break
                            fi
                        elif [ "$flag" = "i" ]; then
                            saw_explicit_interactive=1
                        elif [ "$flag" = "s" ]; then
                            saw_read_stdin=1
                        else
                            local needs_opt_arg=0
                            if [ "$lower_name" != "fish" ]; then
                                case "$flag" in
                                    o|O) needs_opt_arg=1 ;;
                                esac
                            else
                                case "$flag" in
                                    C|d|f|o|p) needs_opt_arg=1 ;;
                                esac
                            fi
                            if (( needs_opt_arg )); then
                                if (( char_index + 1 >= ${#chars} )); then
                                    consume_next=1
                                fi
                                break
                            fi
                        fi
                        (( char_index += 1 ))
                    done
                    if (( consume_next )); then
                        if (( fish_consumed_command )); then
                            (( index + 1 >= count )) && return 1
                            command_string="${args[index+1]}"
                            has_command_string=1
                        fi
                        (( index += 2 ))
                    else
                        (( index += 1 ))
                    fi
                    continue
                fi
                if [[ "$arg" == -* ]]; then
                    (( index += 1 ))
                    continue
                fi
                if (( saw_command )) && (( ! has_command_string )); then
                    command_string="$arg"
                    has_command_string=1
                fi
                has_positional_script=1
                break
            done

            if (( saw_command )); then
                if (( has_command_string )); then
                    __osc7501_is_simple_interactive_string "$command_string" "$(( depth + 1 ))"
                    return $?
                fi
                return 1
            fi
            if (( has_positional_script )) && (( ! saw_explicit_interactive )) && (( ! saw_read_stdin )); then
                return 1
            fi
            return 0
            ;;
        wsl)
            while (( index < count )); do
                arg="${args[index]}"
                case "$arg" in
                    --list|-l|--status|--version|-v|--help|--shutdown|--terminate|-t|\
                    --unregister|--export|--import|--import-in-place|--update|\
                    --set-default|-s|--set-version|--set-default-version|\
                    --manage|--mount|--unmount|--uninstall|--no-launch|-n)
                        return 1
                        ;;
                    -d|--distribution|--distribution-id|-u|--user|--cd|--shell-type)
                        (( index += 2 ))
                        continue
                        ;;
                    --distribution=*|--distribution-id=*|--user=*|--cd=*|--shell-type=*)
                        (( index += 1 ))
                        continue
                        ;;
                    -e|--exec|--)
                        (( index + 1 < count )) || return 1
                        __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "${args[index+1]}" "${args[@]:index+2}"
                        return $?
                        ;;
                    \~)
                        (( index += 1 ))
                        continue
                        ;;
                    -*)
                        (( index += 1 ))
                        continue
                        ;;
                    *)
                        __osc7501_is_interactive_invocation "$has_piped_input" "$(( depth + 1 ))" "$arg" "${args[@]:index+1}"
                        return $?
                        ;;
                esac
            done
            (( has_piped_input )) && return 1
            return 0
            ;;
        pwsh|powershell)
            (( has_piped_input )) && return 1
            local saw_no_exit=0
            local saw_non_interactive=0
            local saw_batch_target=0
            while (( index < count )); do
                arg="${args[index]}"
                local is_pwsh=0
                [ "$lower_name" = "pwsh" ] && is_pwsh=1
                __osc7501_normalize_pwsh_switch "$arg" "$is_pwsh"
                local normalized="$__osc7501_reply"
                local has_inline=0
                if [[ "$normalized" == *:* ]]; then
                    normalized="${normalized%%:*}"
                    has_inline=1
                fi
                local option_lower="${normalized,,}"
                if [ "$option_lower" = "-?" ] || \
                   __osc7501_is_option_prefix "$option_lower" "-Help" 2 || \
                   [ "$option_lower" = "-h" ] || \
                   [ "$arg" = "--help" ] || \
                   [ "$arg" = "--version" ] || \
                   [ "$option_lower" = "-s" ] || \
                   __osc7501_is_option_prefix "$option_lower" "-SSHServerMode" 5; then
                    return 1
                fi
                if __osc7501_is_option_prefix "$option_lower" "-Version" 2; then
                    if [ "$lower_name" = "pwsh" ]; then
                        return 1
                    fi
                    (( ! has_inline )) && (( index + 1 >= count )) && return 1
                    (( ! has_inline )) && (( index += 1 ))
                    (( index += 1 ))
                    continue
                fi
                if __osc7501_is_option_prefix "$option_lower" "-NoExit" 4; then
                    saw_no_exit=1
                    (( index += 1 ))
                    continue
                fi
                if __osc7501_is_option_prefix "$option_lower" "-NonInteractive" 5; then
                    saw_non_interactive=1
                    (( index += 1 ))
                    continue
                fi
                if [ "$option_lower" = "-ec" ] || \
                   __osc7501_is_option_prefix "$option_lower" "-EncodedCommand" 2; then
                    saw_batch_target=1
                    (( ! has_inline )) && (( index += 1 ))
                    (( index += 1 ))
                    continue
                fi
                if [ "$option_lower" = "-ea" ] || [ "$option_lower" = "-ep" ] || [ "$option_lower" = "-ex" ] || \
                   [ "$option_lower" = "-if" ] || [ "$option_lower" = "-of" ] || [ "$option_lower" = "-wd" ] || \
                   __osc7501_is_option_prefix "$option_lower" "-EncodedArguments" 9 || \
                   __osc7501_is_option_prefix "$option_lower" "-ExecutionPolicy" 3 || \
                   __osc7501_is_option_prefix "$option_lower" "-ConfigurationName" 7 || \
                   __osc7501_is_option_prefix "$option_lower" "-ConfigurationFile" 15 || \
                   __osc7501_is_option_prefix "$option_lower" "-CustomPipeName" 3 || \
                   __osc7501_is_option_prefix "$option_lower" "-SettingsFile" 3 || \
                   __osc7501_is_option_prefix "$option_lower" "-InputFormat" 4 || \
                   __osc7501_is_option_prefix "$option_lower" "-OutputFormat" 2 || \
                   __osc7501_is_option_prefix "$option_lower" "-WindowStyle" 2 || \
                   __osc7501_is_option_prefix "$option_lower" "-WorkingDirectory" 3 || \
                   __osc7501_is_option_prefix "$option_lower" "-PSConsoleFile" 4; then
                    (( ! has_inline )) && (( index += 1 ))
                    (( index += 1 ))
                    continue
                fi
                if [ "$option_lower" = "-cwa" ] || \
                   __osc7501_is_option_prefix "$option_lower" "-CommandWithArgs" 9 || \
                   __osc7501_is_option_prefix "$option_lower" "-Command" 2 || \
                   __osc7501_is_option_prefix "$option_lower" "-File" 2; then
                    saw_batch_target=1
                    break
                fi
                if [[ "$arg" == -* ]] && [ "$arg" != "-" ]; then
                    (( index += 1 ))
                    continue
                fi
                saw_batch_target=1
                break
            done
            (( saw_no_exit )) && return 0
            (( saw_batch_target || saw_non_interactive )) && return 1
            return 0
            ;;
    esac

    return 1
}

__osc7501_build_command_label() {
    local command_word="${1:-}"
    shift 1 2>/dev/null || true
    __osc7501_extract_leaf_name "$command_word"
    local leaf="$__osc7501_reply"
    [ -z "$leaf" ] && { __osc7501_reply="Command"; return; }
    __osc7501_strip_windows_extension "${leaf,,}"
    local lower="$__osc7501_reply"

    local label="$leaf"
    case "$lower" in
        git|cargo|npm|pnpm|yarn|bun|dotnet|docker|podman|kubectl|gh|az|rustup|go|pip|uv|poetry|apt|apt-get|brew|systemctl|cmake|ctest)
            local first_arg="${1:-}"
            if __osc7501_is_safe_subcommand "$first_arg"; then
                label="$leaf $first_arg"
            fi
            ;;
    esac

    __osc7501_sanitize_and_truncate "$label" 64
    [ -n "$__osc7501_reply" ] || __osc7501_reply="Command"
}

# Pure-Bash tokenizer and classifier.
# Sets globals: __osc7501_is_comment_only (0/1), __osc7501_skip (0/1), __osc7501_label.
__osc7501_push_token() {
    tokens+=("$current")
    kinds+=("WORD")
    assign_flags+=("$is_assignment")
    if (( expecting_delimiter )); then
        pending_delimiters+=("$current")
        pending_tab_strips+=("$expecting_tab_strip")
        expecting_delimiter=0
        expecting_tab_strip=0
    fi
    current=""
    has_token=0
    prefix_had_quote=0
    saw_subscript=0
    saw_unquoted_equals=0
    is_assignment=0
}

__osc7501_consume_backtick() {
    current+='`'
    (( index += 1 ))
    local bt_char=""
    while (( index < length )); do
        bt_char="${line:index:1}"
        current+="$bt_char"
        if [ "$bt_char" = '\' ] && (( index + 1 < length )); then
            current+="${line:index+1:1}"
            (( index += 2 ))
            continue
        fi
        (( index += 1 ))
        [ "$bt_char" = '`' ] && break
    done
}

__osc7501_consume_command_substitution() {
    local depth="${1:-0}"
    if (( depth > 8 )); then
        current+='$('
        (( index += 2 ))
        return
    fi
    current+='$('
    (( index += 2 ))
    local sub_depth=1
    local sub_single=0
    local sub_double=0
    local sub_ansi=0
    local sub_char=""
    while (( index < length && sub_depth > 0 )); do
        sub_char="${line:index:1}"
        if (( sub_ansi )); then
            current+="$sub_char"
            if [ "$sub_char" = "'" ]; then
                sub_ansi=0
            elif [ "$sub_char" = '\' ] && (( index + 1 < length )); then
                current+="${line:index+1:1}"
                (( index += 1 ))
            fi
        elif (( sub_single )); then
            current+="$sub_char"
            [ "$sub_char" = "'" ] && sub_single=0
        elif (( sub_double )); then
            if [ "$sub_char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '(' ]; then
                __osc7501_consume_command_substitution "$(( depth + 1 ))"
                continue
            elif [ "$sub_char" = '`' ]; then
                __osc7501_consume_backtick
                continue
            elif [ "$sub_char" = '"' ]; then
                current+='"'
                sub_double=0
            elif [ "$sub_char" = '\' ] && (( index + 1 < length )); then
                current+="\\${line:index+1:1}"
                (( index += 1 ))
            else
                current+="$sub_char"
            fi
        else
            if [ "$sub_char" = '\' ] && (( index + 1 < length )); then
                current+="\\${line:index+1:1}"
                (( index += 1 ))
            elif [ "$sub_char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = "'" ]; then
                current+="$'"
                sub_ansi=1
                (( index += 1 ))
            elif [ "$sub_char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '(' ]; then
                __osc7501_consume_command_substitution "$(( depth + 1 ))"
                continue
            elif [ "$sub_char" = '`' ]; then
                __osc7501_consume_backtick
                continue
            elif [ "$sub_char" = "'" ]; then
                current+="'"
                sub_single=1
            elif [ "$sub_char" = '"' ]; then
                current+='"'
                sub_double=1
            elif [ "$sub_char" = '(' ]; then
                current+='('
                (( sub_depth += 1 ))
            elif [ "$sub_char" = ')' ]; then
                current+=')'
                sub_depth=$(( sub_depth - 1 ))
            else
                current+="$sub_char"
            fi
        fi
        (( index += 1 ))
    done
}

__osc7501_classify_line() {
    local line="${1:-}"
    __osc7501_is_comment_only=0
    __osc7501_skip=0
    __osc7501_label="Command"
    __osc7501_has_non_setup=0

    # Inspect at most 512 characters so long arguments to agent CLIs (e.g. `claude '...'`)
    # still classify cleanly while multi-kilobyte pastes never stall the prompt.
    local length=${#line}
    local line_truncated=0
    if (( length > 512 )); then
        line="${line:0:512}"
        length=512
        line_truncated=1
    fi

    local index=0
    local -a tokens=()
    local -a kinds=()
    local -a assign_flags=()
    local -a pending_delimiters=()
    local -a pending_tab_strips=()
    local expecting_delimiter=0
    local expecting_tab_strip=0

    local in_single=0
    local in_double=0
    local in_ansi_single=0
    local has_token=0
    local prefix_had_quote=0
    local saw_subscript=0
    local saw_unquoted_equals=0
    local is_assignment=0
    local current=""
    local char="" next_char=""

    while (( index < length )); do
        char="${line:index:1}"

        if (( in_ansi_single )); then
            if [ "$char" = "'" ]; then
                in_ansi_single=0
            elif [ "$char" = '\' ] && (( index + 1 < length )); then
                current+="${line:index+1:1}"
                (( index += 1 ))
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi

        if (( in_single )); then
            if [ "$char" = "'" ]; then
                in_single=0
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi

        if (( in_double )); then
            if [ "$char" = '"' ]; then
                in_double=0
            elif [ "$char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '(' ]; then
                __osc7501_consume_command_substitution 0
                continue
            elif [ "$char" = '`' ]; then
                __osc7501_consume_backtick
                continue
            elif [ "$char" = '\' ] && (( index + 1 < length )); then
                next_char="${line:index+1:1}"
                if [ "$next_char" = $'\n' ]; then
                    (( index += 1 ))
                elif [ "$next_char" = '"' ] || [ "$next_char" = '\' ] || [ "$next_char" = '$' ] || [ "$next_char" = '`' ]; then
                    current+="$next_char"
                    (( index += 1 ))
                else
                    current+="$char"
                fi
            else
                current+="$char"
            fi
            (( index += 1 ))
            continue
        fi

        if [ "$char" = '\' ] && (( index + 1 < length )); then
            next_char="${line:index+1:1}"
            if [ "$next_char" = $'\n' ]; then
                (( index += 2 ))
                continue
            fi
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            current+="$next_char"
            (( index += 2 ))
            continue
        fi

        if [ "$char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = "'" ]; then
            in_ansi_single=1
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            (( index += 2 ))
            continue
        fi

        if [ "$char" = '$' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '(' ]; then
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            __osc7501_consume_command_substitution 0
            continue
        fi

        if [ "$char" = '`' ]; then
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            __osc7501_consume_backtick
            continue
        fi

        if [ "$char" = "'" ]; then
            in_single=1
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            (( index += 1 ))
            continue
        fi

        if [ "$char" = '"' ]; then
            in_double=1
            has_token=1
            (( ! saw_unquoted_equals && ! saw_subscript )) && prefix_had_quote=1
            (( index += 1 ))
            continue
        fi

        if [ "$char" = '#' ] && (( ! has_token )); then
            while (( index < length )) && [ "${line:index:1}" != $'\n' ]; do
                (( index += 1 ))
            done
            continue
        fi

        if [ "$char" = ' ' ] || [ "$char" = $'\t' ] || [ "$char" = $'\r' ]; then
            (( has_token )) && __osc7501_push_token
            (( index += 1 ))
            continue
        fi

        if [ "$char" = $'\n' ]; then
            (( has_token )) && __osc7501_push_token
            tokens+=($'\n')
            kinds+=("OP")
            assign_flags+=(0)
            (( index += 1 ))
            if (( ${#pending_delimiters[@]} > 0 )); then
                local doc_index=0
                local doc_count=${#pending_delimiters[@]}
                while (( index < length && doc_index < doc_count )); do
                    local line_end=$index
                    while (( line_end < length )) && [ "${line:line_end:1}" != $'\n' ]; do
                        (( line_end += 1 ))
                    done
                    local doc_line="${line:index:line_end-index}"
                    doc_line="${doc_line%$'\r'}"
                    if (( pending_tab_strips[doc_index] )); then
                        local no_tabs="${doc_line%%[!$'\t']*}"
                        doc_line="${doc_line#"$no_tabs"}"
                    fi
                    if [ "$doc_line" = "${pending_delimiters[doc_index]}" ]; then
                        (( doc_index += 1 ))
                    fi
                    if (( line_end < length )); then
                        index=$(( line_end + 1 ))
                    else
                        index=$line_end
                    fi
                done
                pending_delimiters=()
                pending_tab_strips=()
            fi
            continue
        fi

        # Redirections: numeric prefix like 2>&1 or 2>file when no non-digit prefix exists.
        case "$char" in
            [0-9])
                if (( ! has_token )) || __osc7501_is_ascii_digits "$current"; then
                    if (( index + 1 < length )) && { [ "${line:index+1:1}" = '>' ] || [ "${line:index+1:1}" = '<' ]; }; then
                        current=""
                        has_token=0
                        (( index += 1 ))
                        char="${line:index:1}"
                    fi
                fi
                ;;
        esac

        if [ "$char" = '<' ] || [ "$char" = '>' ]; then
            (( has_token )) && __osc7501_push_token
            local redirection="$char"
            (( index += 1 ))
            if (( index < length )); then
                next_char="${line:index:1}"
                if [ "$char" = '<' ] && [ "$next_char" = '<' ]; then
                    redirection+="<"
                    (( index += 1 ))
                    if (( index < length )) && [ "${line:index:1}" = '<' ]; then
                        redirection+="<"
                        (( index += 1 ))
                    elif (( index < length )) && [ "${line:index:1}" = '-' ]; then
                        redirection+="-"
                        (( index += 1 ))
                    fi
                elif [ "$char" = '>' ] && [ "$next_char" = '>' ]; then
                    redirection+=">"
                    (( index += 1 ))
                elif [ "$next_char" = '&' ]; then
                    redirection+="&"
                    (( index += 1 ))
                    while (( index < length )); do
                        case "${line:index:1}" in
                            [0-9-])
                                redirection+="${line:index:1}"
                                (( index += 1 ))
                                ;;
                            *) break ;;
                        esac
                    done
                    tokens+=("$redirection")
                    kinds+=("REDIRECTION_CLOSED")
                    assign_flags+=(0)
                    continue
                elif [ "$next_char" = '|' ] && [ "$char" = '>' ]; then
                    redirection+="|"
                    (( index += 1 ))
                elif [ "$next_char" = '>' ] && [ "$char" = '<' ]; then
                    redirection+=">"
                    (( index += 1 ))
                fi
            fi
            if [ "$redirection" = "<<" ] || [ "$redirection" = "<<-" ]; then
                expecting_delimiter=1
                if [ "$redirection" = "<<-" ]; then
                    expecting_tab_strip=1
                else
                    expecting_tab_strip=0
                fi
            fi
            tokens+=("$redirection")
            kinds+=("REDIRECTION")
            assign_flags+=(0)
            continue
        fi

        if [ "$char" = '&' ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '>' ]; then
            (( has_token )) && __osc7501_push_token
            (( index += 2 ))
            if (( index < length )) && [ "${line:index:1}" = '>' ]; then
                (( index += 1 ))
            fi
            tokens+=("&>")
            kinds+=("REDIRECTION")
            assign_flags+=(0)
            continue
        fi

        case "$char" in
            ';'|'&'|'|'|'('|')')
                (( has_token )) && __osc7501_push_token
                local op="$char"
                if (( index + 1 < length )); then
                    next_char="${line:index+1:1}"
                    if { [ "$char" = '&' ] && [ "$next_char" = '&' ]; } || \
                       { [ "$char" = '|' ] && { [ "$next_char" = '|' ] || [ "$next_char" = '&' ]; }; } || \
                       { [ "$char" = ';' ] && [ "$next_char" = ';' ]; }; then
                        op+="$next_char"
                        (( index += 1 ))
                        if [ "$op" = ";;" ] && (( index + 1 < length )) && [ "${line:index+1:1}" = '&' ]; then
                            op+="&"
                            (( index += 1 ))
                        fi
                    elif [ "$char" = ';' ] && [ "$next_char" = '&' ]; then
                        op+="$next_char"
                        (( index += 1 ))
                    fi
                fi
                local op_flag=0
                if [ "$op" = "(" ] && (( index + 1 < length )) && [ "${line:index+1:1}" = "(" ]; then
                    op_flag=1
                fi
                tokens+=("$op")
                kinds+=("OP")
                assign_flags+=("$op_flag")
                (( index += 1 ))
                continue
                ;;
        esac

        if [ "$char" = '[' ] && (( ! saw_unquoted_equals )) && (( ! saw_subscript )); then
            saw_subscript=1
        fi

        if [ "$char" = '=' ] && (( ! saw_unquoted_equals )); then
            saw_unquoted_equals=1
            if __osc7501_is_assignment_lhs "$current" "$prefix_had_quote"; then
                is_assignment=1
            fi
        fi
        has_token=1
        current+="$char"
        (( index += 1 ))
    done

    if (( has_token )); then
        tokens+=("$current")
        kinds+=("WORD")
        assign_flags+=("$is_assignment")
    fi

    # Genuine unclosed quotes stay non-skipped so parser errors report state=error;
    # prefix-truncated long lines still classify parsed commands.
    if (( ! line_truncated )) && (( in_single || in_double || in_ansi_single )); then
        return
    fi

    local token_count=${#tokens[@]}
    local has_non_newline_token=0
    local check_index=0
    while (( check_index < token_count )); do
        if [ "${kinds[check_index]}" != "OP" ] || [ "${tokens[check_index]}" != $'\n' ]; then
            has_non_newline_token=1
            break
        fi
        (( check_index += 1 ))
    done

    if (( ! has_non_newline_token )); then
        if (( line_truncated )); then
            return
        fi
        __osc7501_is_comment_only=1
        __osc7501_skip=1
        __osc7501_label=""
        return
    fi

    local __osc7501_found_interactive=0
    local __osc7501_tok_label=""
    local __osc7501_tok_has_non_setup=0
    local __osc7501_tok_has_fg=0
    local __osc7501_tok_has_bg=0
    __osc7501_classify_tokens 0 "$token_count" 0
    if (( __osc7501_found_interactive )) || { (( __osc7501_tok_has_bg )) && (( ! __osc7501_tok_has_fg )); }; then
        __osc7501_skip=1
        __osc7501_label=""
        return
    fi

    __osc7501_skip=0
    __osc7501_has_non_setup="$__osc7501_tok_has_non_setup"
    [ -n "$__osc7501_tok_label" ] && __osc7501_label="$__osc7501_tok_label" || __osc7501_label="Command"
}

__osc7501_classify_tokens() {
    local position="${1:-0}"
    local limit="${2:-0}"
    local depth="${3:-0}"
    local inherited_stdin="${4:-0}"
    if (( depth > 8 )); then
        __osc7501_tok_label=""
        __osc7501_tok_has_non_setup=0
        __osc7501_tok_has_fg=0
        __osc7501_tok_has_bg=0
        return
    fi

    local saw_foreground_statement=0
    local saw_background_statement=0
    local non_setup_count=0
    local only_non_setup_is_bare_exit=0
    local first_non_setup_label=""
    local fallback_label=""
    local in_case=0

    while (( position < limit )); do
        while (( position < limit )) && [ "${kinds[position]}" = "OP" ]; do
            case "${tokens[position]}" in
                ';'|$'\n'|'&&'|'||'|';;'|';&'|';;&') (( position += 1 )) ;;
                *) break ;;
            esac
        done
        (( position >= limit )) && break

        # Detect and skip deferred function definitions (`foo() { ... }`, `function foo { ... }`, `foo() ( ... )`).
        local function_body_start=-1
        local function_open_token="{"
        local function_close_token="}"
        if [ "${kinds[position]}" = "WORD" ] && [ "${tokens[position]}" = "function" ] && (( position + 1 < limit )) && [ "${kinds[position+1]}" = "WORD" ]; then
            local probe=$(( position + 2 ))
            if (( probe + 1 < limit )) && [ "${tokens[probe]}" = "(" ] && [ "${tokens[probe+1]}" = ")" ]; then
                (( probe += 2 ))
            fi
            while (( probe < limit )) && [ "${kinds[probe]}" = "OP" ] && [ "${tokens[probe]}" = $'\n' ]; do
                (( probe += 1 ))
            done
            if (( probe < limit )); then
                if [ "${tokens[probe]}" = "{" ]; then
                    function_body_start=$probe
                    function_open_token="{"
                    function_close_token="}"
                elif [ "${tokens[probe]}" = "(" ]; then
                    function_body_start=$probe
                    function_open_token="("
                    function_close_token=")"
                fi
            fi
        elif [ "${kinds[position]}" = "WORD" ] && (( position + 2 < limit )) && [ "${tokens[position+1]}" = "(" ] && [ "${tokens[position+2]}" = ")" ]; then
            local probe=$(( position + 3 ))
            while (( probe < limit )) && [ "${kinds[probe]}" = "OP" ] && [ "${tokens[probe]}" = $'\n' ]; do
                (( probe += 1 ))
            done
            if (( probe < limit )); then
                if [ "${tokens[probe]}" = "{" ]; then
                    function_body_start=$probe
                    function_open_token="{"
                    function_close_token="}"
                elif [ "${tokens[probe]}" = "(" ]; then
                    function_body_start=$probe
                    function_open_token="("
                    function_close_token=")"
                fi
            fi
        fi

        if (( function_body_start >= 0 )); then
            local body_depth=0
            position=$function_body_start
            while (( position < limit )); do
                if [ "${tokens[position]}" = "$function_open_token" ]; then
                    (( body_depth += 1 ))
                elif [ "${tokens[position]}" = "$function_close_token" ]; then
                    body_depth=$(( body_depth - 1 ))
                    if (( body_depth <= 0 )); then
                        (( position += 1 ))
                        break
                    fi
                fi
                (( position += 1 ))
            done
            continue
        fi

        # Collect one sequential statement up to top-level separator (; && || & ;; \n).
        local statement_start=$position
        local parenthesis_depth=0
        local brace_depth=0
        local bracket_depth=0
        local statement_terminator=""
        while (( position < limit )); do
            local token="${tokens[position]}"
            local kind="${kinds[position]}"
            if [ "$kind" = "OP" ]; then
                if [ "$token" = "(" ]; then
                    (( parenthesis_depth += 1 ))
                elif [ "$token" = ")" ]; then
                    (( parenthesis_depth > 0 )) && parenthesis_depth=$(( parenthesis_depth - 1 ))
                elif (( parenthesis_depth == 0 && brace_depth == 0 && bracket_depth == 0 )); then
                    case "$token" in
                        ';'|'&&'|'||'|'&'|';;'|';&'|';;&'|$'\n')
                            statement_terminator="$token"
                            break
                            ;;
                    esac
                fi
            elif [ "$kind" = "WORD" ]; then
                if [ "$token" = "{" ]; then
                    (( brace_depth += 1 ))
                elif [ "$token" = "}" ] && (( brace_depth > 0 )); then
                    brace_depth=$(( brace_depth - 1 ))
                elif [ "$token" = "[[" ]; then
                    (( bracket_depth += 1 ))
                elif [ "$token" = "]]" ] && (( bracket_depth > 0 )); then
                    bracket_depth=$(( bracket_depth - 1 ))
                fi
            fi
            (( position += 1 ))
        done
        local statement_end=$position
        if [ -n "$statement_terminator" ]; then
            (( position += 1 ))
        fi

        if [ "$statement_terminator" = "&" ]; then
            saw_background_statement=1
            continue
        fi

        # Inspect pipeline stages inside [statement_start, statement_end).
        local stage_start=$statement_start
        local stage_has_pipe=0
        local stage_count=0
        local statement_has_fg=0
        local first_stage_label=""
        local first_stage_leaf=""
        local first_stage_was_group=0
        local statement_is_setup=1

        while (( stage_start < statement_end )); do
            local stage_scan=$stage_start
            local stage_parenthesis=0
            local stage_brace=0
            local stage_bracket=0
            local case_pat_consumed=0
            while (( stage_scan < statement_end )); do
                local st="${tokens[stage_scan]}"
                local sk="${kinds[stage_scan]}"
                if [ "$sk" = "OP" ]; then
                    if [ "$st" = "(" ]; then
                        (( stage_parenthesis += 1 ))
                    elif [ "$st" = ")" ]; then
                        if (( stage_parenthesis > 0 )); then
                            stage_parenthesis=$(( stage_parenthesis - 1 ))
                        fi
                    elif (( stage_parenthesis == 0 && stage_brace == 0 && stage_bracket == 0 )) && { [ "$st" = "|" ] || [ "$st" = "|&" ]; }; then
                        break
                    fi
                elif [ "$sk" = "WORD" ]; then
                    if [ "$st" = "{" ]; then
                        (( stage_brace += 1 ))
                    elif [ "$st" = "}" ] && (( stage_brace > 0 )); then
                        stage_brace=$(( stage_brace - 1 ))
                    elif [ "$st" = "[[" ]; then
                        (( stage_bracket += 1 ))
                    elif [ "$st" = "]]" ] && (( stage_bracket > 0 )); then
                        stage_bracket=$(( stage_bracket - 1 ))
                    fi
                fi
                (( stage_scan += 1 ))
            done

            local s_lo=$stage_start
            local s_hi=$stage_scan
            local stage_has_stdin_redirection=0

            # Strip leading `!` negation, `time [-p]`, compound flow keywords, and `case` patterns.
            while (( s_lo < s_hi )); do
                if [ "${kinds[s_lo]}" = "OP" ] && [ "${tokens[s_lo]}" = $'\n' ]; then
                    (( s_lo += 1 ))
                    continue
                fi
                if [ "${kinds[s_lo]}" != "WORD" ]; then
                    break
                fi
                local kw="${tokens[s_lo]}"
                if [ "$kw" = "case" ]; then
                    in_case=1
                    while (( s_lo < s_hi )) && [ "${tokens[s_lo]}" != "in" ]; do
                        (( s_lo += 1 ))
                    done
                    (( s_lo < s_hi )) && (( s_lo += 1 ))
                    continue
                fi
                if (( in_case )) && (( ! case_pat_consumed )); then
                    local k=$s_lo
                    local matched_paren=-1
                    while (( k < s_hi )); do
                        if [ "${kinds[k]}" = "OP" ] && [ "${tokens[k]}" = ")" ]; then
                            matched_paren=$k
                            break
                        fi
                        (( k += 1 ))
                    done
                    if (( matched_paren >= 0 )); then
                        s_lo=$(( matched_paren + 1 ))
                        case_pat_consumed=1
                        continue
                    fi
                fi
                case "$kw" in
                    '!') (( s_lo += 1 )); continue ;;
                    time)
                        (( s_lo += 1 ))
                        if (( s_lo < s_hi )) && [ "${kinds[s_lo]}" = "WORD" ] && [ "${tokens[s_lo]}" = "-p" ]; then
                            (( s_lo += 1 ))
                        fi
                        continue
                        ;;
                    if|elif|else|then|while|until|do|fi|done)
                        (( s_lo += 1 ))
                        continue
                        ;;
                    'esac')
                        in_case=0
                        (( s_lo += 1 ))
                        continue
                        ;;
                    for|select)
                        s_lo=$s_hi
                        break
                        ;;
                esac
                break
            done

            # Skip `[[ ... ]]` conditional expressions so operators/operands inside are never treated as commands.
            if (( s_lo < s_hi )) && [ "${kinds[s_lo]}" = "WORD" ] && [ "${tokens[s_lo]}" = "[[" ]; then
                statement_has_fg=1
                if [ -z "$first_stage_label" ]; then
                    first_stage_label="[["
                    statement_is_setup=1
                fi
                (( stage_count += 1 ))
                stage_has_pipe=1
                stage_start=$(( stage_scan + 1 ))
                continue
            fi

            # Check if the stage (after leading `!`/keywords and before trailing redirections) is a group `( ... )` or `{ ...; }`.
            local is_group=0
            local inner_lo=0
            local inner_hi=0
            local group_match_index=-1
            local group_open_tok=""
            if (( s_lo < s_hi )); then
                local open_tok="${tokens[s_lo]}"
                local open_kind="${kinds[s_lo]}"
                local close_tok=""
                local close_kind=""
                if [ "$open_kind" = "OP" ] && [ "$open_tok" = "(" ]; then
                    close_tok=")"
                    close_kind="OP"
                elif [ "$open_kind" = "WORD" ] && [ "$open_tok" = "{" ]; then
                    close_tok="}"
                    close_kind="WORD"
                fi
                if [ -n "$close_tok" ]; then
                    local group_depth=0
                    local match_index=-1
                    local g=$s_lo
                    while (( g < s_hi )); do
                        if [ "${kinds[g]}" = "$open_kind" ] && [ "${tokens[g]}" = "$open_tok" ]; then
                            (( group_depth += 1 ))
                        elif [ "${kinds[g]}" = "$close_kind" ] && [ "${tokens[g]}" = "$close_tok" ]; then
                            group_depth=$(( group_depth - 1 ))
                            if (( group_depth == 0 )); then
                                match_index=$g
                                break
                            fi
                        fi
                        (( g += 1 ))
                    done
                    if (( match_index > s_lo )); then
                        local redirection_ok=1
                        local r=$(( match_index + 1 ))
                        while (( r < s_hi )); do
                            if [ "${kinds[r]}" = "REDIRECTION" ]; then
                                case "${tokens[r]}" in
                                    \<*) stage_has_stdin_redirection=1 ;;
                                esac
                                (( r += 2 ))
                                if (( r > s_hi )); then
                                    redirection_ok=0
                                    break
                                fi
                            elif [ "${kinds[r]}" = "REDIRECTION_CLOSED" ]; then
                                case "${tokens[r]}" in
                                    \<\&-*) ;;
                                    \<*) stage_has_stdin_redirection=1 ;;
                                esac
                                (( r += 1 ))
                            else
                                redirection_ok=0
                                break
                            fi
                        done
                        if (( redirection_ok )); then
                            is_group=1
                            group_match_index=$match_index
                            group_open_tok="$open_tok"
                            inner_lo=$(( s_lo + 1 ))
                            inner_hi=$match_index
                            while (( inner_lo < inner_hi )) && [ "${kinds[inner_hi-1]}" = "OP" ] && { [ "${tokens[inner_hi-1]}" = ";" ] || [ "${tokens[inner_hi-1]}" = $'\n' ]; }; do
                                inner_hi=$(( inner_hi - 1 ))
                            done
                        fi
                    fi
                fi
            fi

            if (( is_group )); then
                # Distinguish `(( ... ))` arithmetic evaluation from subshell `( ... )` groups.
                if [ "$group_open_tok" = "(" ] && (( assign_flags[s_lo] == 1 )) && (( s_lo + 1 < group_match_index )) && [ "${kinds[s_lo+1]}" = "OP" ] && [ "${tokens[s_lo+1]}" = "(" ]; then
                    local arithmetic_depth=0
                    local arithmetic_match=-1
                    local a=$(( s_lo + 1 ))
                    while (( a < group_match_index )); do
                        if [ "${kinds[a]}" = "OP" ]; then
                            if [ "${tokens[a]}" = "(" ]; then
                                (( arithmetic_depth += 1 ))
                            elif [ "${tokens[a]}" = ")" ]; then
                                arithmetic_depth=$(( arithmetic_depth - 1 ))
                                if (( arithmetic_depth == 0 )); then
                                    arithmetic_match=$a
                                    break
                                fi
                            fi
                        fi
                        (( a += 1 ))
                    done
                    if (( arithmetic_match == group_match_index - 1 )); then
                        statement_has_fg=1
                        if [ -z "$first_stage_label" ]; then
                            first_stage_label="Command"
                            statement_is_setup=1
                        fi
                        stage_has_pipe=1
                        stage_start=$(( stage_scan + 1 ))
                        continue
                    fi
                fi

                local group_stdin=$(( inherited_stdin || stage_has_pipe || stage_has_stdin_redirection ))
                __osc7501_classify_tokens "$inner_lo" "$inner_hi" "$(( depth + 1 ))" "$group_stdin"
                (( __osc7501_found_interactive )) && return
                (( __osc7501_tok_has_fg )) && statement_has_fg=1
                (( __osc7501_tok_has_bg )) && saw_background_statement=1
                if [ -z "$first_stage_label" ] && [ -n "$__osc7501_tok_label" ]; then
                    first_stage_label="$__osc7501_tok_label"
                    first_stage_was_group=1
                    (( __osc7501_tok_has_non_setup )) && statement_is_setup=0
                fi
                (( stage_count += 1 ))
                stage_has_pipe=1
                stage_start=$(( stage_scan + 1 ))
                continue
            fi

            # Collect words inside this simple command stage and detect stdin redirections (<, <<, <<<, <>).
            local -a stage_words=()
            local saw_command_word=0
            local w=$s_lo
            while (( w < s_hi )); do
                local wk="${kinds[w]}"
                local wt="${tokens[w]}"
                if [ "$wk" = "REDIRECTION" ]; then
                    case "$wt" in
                        \<*) stage_has_stdin_redirection=1 ;;
                    esac
                    (( w += 2 ))
                    continue
                fi
                if [ "$wk" = "REDIRECTION_CLOSED" ]; then
                    case "$wt" in
                        \<\&-*) ;;
                        \<*) stage_has_stdin_redirection=1 ;;
                    esac
                    (( w += 1 ))
                    continue
                fi
                if [ "$wk" = "OP" ]; then
                    (( w += 1 ))
                    continue
                fi
                if (( ! saw_command_word )); then
                    if (( assign_flags[w] == 1 )); then
                        if (( w + 1 < s_hi )) && [ "${kinds[w+1]}" = "OP" ] && [ "${tokens[w+1]}" = "(" ]; then
                            case "$wt" in
                                *=)
                                    local array_depth=1
                                    (( w += 2 ))
                                    while (( w < s_hi && array_depth > 0 )); do
                                        if [ "${kinds[w]}" = "OP" ]; then
                                            if [ "${tokens[w]}" = "(" ]; then
                                                (( array_depth += 1 ))
                                            elif [ "${tokens[w]}" = ")" ]; then
                                                array_depth=$(( array_depth - 1 ))
                                            fi
                                        fi
                                        (( w += 1 ))
                                    done
                                    continue
                                    ;;
                            esac
                        fi
                        (( w += 1 ))
                        continue
                    fi
                    saw_command_word=1
                fi
                stage_words+=("$wt")
                (( w += 1 ))
            done

            if (( ${#stage_words[@]} > 0 )); then
                statement_has_fg=1
                local command_word="${stage_words[0]}"
                local stage_has_input=$(( inherited_stdin || stage_has_pipe || stage_has_stdin_redirection ))
                if __osc7501_is_interactive_invocation "$stage_has_input" 0 "$command_word" "${stage_words[@]:1}"; then
                    __osc7501_found_interactive=1
                    return
                fi

                if [ -z "$first_stage_label" ]; then
                    __osc7501_build_command_label "$command_word" "${stage_words[@]:1}"
                    first_stage_label="$__osc7501_reply"
                    __osc7501_extract_leaf_name "$command_word"
                    __osc7501_strip_windows_extension "${__osc7501_reply,,}"
                    local command_leaf_lower="$__osc7501_reply"
                    first_stage_leaf="$command_leaf_lower"
                    case "$command_leaf_lower" in
                        cd|pushd|popd|export|unset|local|declare|typeset|readonly|true|:|'['|'[['|test)
                            statement_is_setup=1
                            ;;
                        *)
                            statement_is_setup=0
                            ;;
                    esac
                fi
            fi

            (( stage_count += 1 ))
            stage_has_pipe=1
            stage_start=$(( stage_scan + 1 ))
        done

        if (( statement_has_fg )); then
            saw_foreground_statement=1
            if (( ! statement_is_setup )); then
                (( non_setup_count += 1 ))
                if (( depth == 0 && non_setup_count == 1 && stage_count == 1 && ! first_stage_was_group )); then
                    case "$first_stage_leaf" in
                        exit|logout) only_non_setup_is_bare_exit=1 ;;
                        *) only_non_setup_is_bare_exit=0 ;;
                    esac
                else
                    only_non_setup_is_bare_exit=0
                fi
            fi
        fi
        if [ -n "$first_stage_label" ]; then
            [ -z "$fallback_label" ] && fallback_label="$first_stage_label"
            if (( ! statement_is_setup )) && [ -z "$first_non_setup_label" ]; then
                first_non_setup_label="$first_stage_label"
            fi
        fi
    done

    if (( depth == 0 && non_setup_count == 1 && only_non_setup_is_bare_exit && ! saw_background_statement )); then
        __osc7501_found_interactive=1
        return
    fi

    __osc7501_found_interactive=0
    __osc7501_tok_has_fg=$saw_foreground_statement
    __osc7501_tok_has_bg=$saw_background_statement
    if [ -n "$first_non_setup_label" ]; then
        __osc7501_tok_label="$first_non_setup_label"
        __osc7501_tok_has_non_setup=1
    else
        __osc7501_tok_label="$fallback_label"
        __osc7501_tok_has_non_setup=0
    fi
}

__osc7501_read_last_history_line() {
    case ":${SHELLOPTS:-}:" in
        *:history:*) ;;
        *) __osc7501_reply=""; return 1 ;;
    esac
    local target_history="${1:-0}"
    local now_history="${HISTCMD:-0}"
    local fc_offset="-0"
    if (( target_history > 0 && now_history > target_history )); then
        local delta=$(( now_history - target_history ))
        (( delta <= 64 )) && fc_offset="-$delta"
    fi
    local raw_entry=""
    raw_entry="$(builtin fc -ln "$fc_offset" "$fc_offset" 2>/dev/null)" || raw_entry=""
    if [ -z "$raw_entry" ] && [ "$fc_offset" != "-0" ]; then
        raw_entry="$(builtin fc -ln -0 2>/dev/null)" || raw_entry=""
    fi
    case "$raw_entry" in
        $'\t '*|$'\t*'*)
            __osc7501_reply="${raw_entry:2}"
            return 0
            ;;
    esac
    raw_entry="$(HISTTIMEFORMAT='' builtin history 1 2>/dev/null)" || { __osc7501_reply=""; return 1; }
    [ -z "$raw_entry" ] && { __osc7501_reply=""; return 1; }
    local leading_ws="${raw_entry%%[![:space:]]*}"
    local trimmed="${raw_entry#"$leading_ws"}"
    local digits="${trimmed%%[!0-9]*}"
    if [ -n "$digits" ]; then
        local after_digits="${trimmed#"$digits"}"
        case "$after_digits" in
            [\*[:space:]][[:space:]]*)
                __osc7501_reply="${after_digits:2}"
                return 0
                ;;
        esac
    fi
    __osc7501_reply="$raw_entry"
    return 0
}

__osc7501_resolve_current_command() {
    local prev_history="${1:-0}"
    local current_history="${2:-0}"
    local target_history="${3:-$current_history}"
    __osc7501_is_comment_only=0
    __osc7501_skip=0
    __osc7501_label="Command"
    __osc7501_has_non_setup=0

    __osc7501_read_last_history_line "$target_history" || return
    local command_line="$__osc7501_reply"

    if (( current_history > prev_history )); then
        __osc7501_classify_line "$command_line"
        return
    fi

    # Track HISTIGNORE/ignorespace and ignoredups/erasedups independently (ignoredups:ignorespace
    # is equivalent to ignoreboth). Suppress repeated TUIs while keeping unrecorded or ignored
    # commands generic so failures are never blamed on an earlier command.
    local has_unrecorded_filter=0
    local has_ignoredups=0
    [ -n "${HISTIGNORE:-}" ] && has_unrecorded_filter=1
    case ":${HISTCONTROL:-}:" in
        *:ignoreboth:*)
            has_unrecorded_filter=1
            has_ignoredups=1
            ;;
    esac
    case ":${HISTCONTROL:-}:" in
        *:ignorespace:*) has_unrecorded_filter=1 ;;
    esac
    case ":${HISTCONTROL:-}:" in
        *:ignoredups:*|*:erasedups:*) has_ignoredups=1 ;;
    esac

    (( ! has_ignoredups )) && return
    if (( ! has_unrecorded_filter )); then
        __osc7501_classify_line "$command_line"
        return
    fi

    __osc7501_classify_line "$command_line"
    if (( ! __osc7501_is_comment_only && __osc7501_skip )); then
        return
    fi
    __osc7501_is_comment_only=0
    __osc7501_skip=0
    __osc7501_label="Command"
}

__osc7501_is_cancel_signal_exit() {
    local code="${1:-0}"
    if (( code > 128 && code <= 192 )); then
        local signal_name=""
        signal_name="$(builtin kill -l "$code" 2>/dev/null)" || signal_name=""
        case "${signal_name#SIG}" in
            INT|TSTP) return 0 ;;
        esac
    fi
    return 1
}

__osc7501_preexec_status() {
    { builtin set +x; } 2>/dev/null
    builtin set +e
    local already_ran="${3:-0}"
    local out=""
    {
        if __osc7501_is_prompt_hook_reachable; then
            (( ! already_ran )) && out="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
            __osc7501_resolve_current_command "${1:-0}" "${2:-0}"
            if (( __osc7501_is_comment_only )); then
                out=""
            elif (( ! __osc7501_skip )); then
                local message_field=""
                __osc7501_encode_status_message "$__osc7501_label"
                [ -n "$__osc7501_reply" ] && message_field=":msg=$__osc7501_reply"
                out+="${__OSC7501_ESCAPE}]7501;app=bash:state=working${message_field}${__OSC7501_BELL}"
            elif (( already_ran )); then
                out+="${__OSC7501_ESCAPE}]7501;app=bash:state=idle${__OSC7501_BELL}"
            fi
        else
            out="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
        fi
    } 2>/dev/null
    [ -n "$out" ] && builtin printf '%s' "$out"
}

__osc7501_build_status_restore() {
    local __osc7501_ec="${1:-0}"
    shift 1 2>/dev/null || true
    local -a __osc7501_stages=("$@")
    local __osc7501_count=${#__osc7501_stages[@]}
    if (( __osc7501_count > 1 )) && [ "${__osc7501_stages[__osc7501_count-1]}" = "$__osc7501_ec" ]; then
        local __osc7501_pipeline="" __osc7501_stage=""
        for __osc7501_stage in "${__osc7501_stages[@]}"; do
            __osc7501_is_ascii_digits "$__osc7501_stage" || { __osc7501_reply="(exit $__osc7501_ec)"; return; }
            [ -n "$__osc7501_pipeline" ] && __osc7501_pipeline+=" | "
            __osc7501_pipeline+="(exit $__osc7501_stage)"
        done
        __osc7501_reply="$__osc7501_pipeline"
        return
    fi
    __osc7501_reply="(exit $__osc7501_ec)"
}

__osc7501_harvest_prompt_commands() {
    local __osc7501_inside_native="${1:-0}"
    local __osc7501_entry=""
    __OSC7501_USER_PROMPT_COMMANDS=()
    for __osc7501_entry in ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"}; do
        __osc7501_strip_wrapper_token "$__osc7501_entry" "__osc7501_prompt_command"
        __osc7501_entry="$__osc7501_reply"
        if (( __osc7501_inside_native )) && [ -n "$__osc7501_entry" ]; then
            __osc7501_strip_wrapper_token "$__osc7501_entry" "__it_shellinteg_prompt"
            __osc7501_entry="$__osc7501_reply"
        fi
        [ -n "$__osc7501_entry" ] && __OSC7501_USER_PROMPT_COMMANDS+=("$__osc7501_entry")
    done
}

__osc7501_run_user_prompt_commands() {
    local __osc7501_inside_native="${1:-0}"
    local __osc7501_status_restore="${2:-(exit 0)}"
    __osc7501_xtrace_after_hooks="${3:-0}"
    __osc7501_errexit_after_hooks="${4:-0}"
    local __osc7501_active_wrapper="__osc7501_prompt_command"
    (( __osc7501_inside_native )) && __osc7501_active_wrapper="__it_shellinteg_prompt"

    local __osc7501_readonly_pc=0
    __osc7501_is_readonly_var PROMPT_COMMAND && __osc7501_readonly_pc=1

    # Recover cleanly when SIGINT unwound an earlier prompt hook while PROMPT_COMMAND
    # held exposed user hooks followed by $__osc7501_active_wrapper; Bash already ran the
    # exposed hooks once on this redraw before reaching us.
    if (( __OSC7501_ACTIVE_EXPOSED )); then
        __OSC7501_ACTIVE_EXPOSED=0
        if (( ! __osc7501_readonly_pc )) && ! __osc7501_is_readonly_var PROMPT_COMMAND; then
            __osc7501_harvest_prompt_commands "$__osc7501_inside_native"
            builtin unset PROMPT_COMMAND
            PROMPT_COMMAND="$__osc7501_active_wrapper"
        fi
        return
    fi

    # Scan PROMPT_COMMAND in both standalone and native-wrapped modes for hooks appended
    # or prepended around our active wrapper (e.g. PROMPT_COMMAND="hook;$PROMPT_COMMAND").
    # Bash already runs/ran those entries via its pre-execution snapshot on this turn,
    # so preserve them for future turns without double-running them now.
    local -a __osc7501_ext_pre=()
    local -a __osc7501_ext_post=()
    local __osc7501_saw_wrapper=0
    local __osc7501_pc_item=""
    local __osc7501_split_pre="" __osc7501_split_post="" __osc7501_split_found=0
    for __osc7501_pc_item in ${PROMPT_COMMAND[@]+"${PROMPT_COMMAND[@]}"}; do
        [ -z "$__osc7501_pc_item" ] && continue
        __osc7501_split_entry_around_wrapper "$__osc7501_pc_item" "$__osc7501_active_wrapper"
        if (( __osc7501_inside_native )); then
            if [ -n "$__osc7501_split_pre" ]; then
                __osc7501_strip_wrapper_token "$__osc7501_split_pre" "__osc7501_prompt_command"
                __osc7501_split_pre="$__osc7501_reply"
            fi
            if [ -n "$__osc7501_split_post" ]; then
                __osc7501_strip_wrapper_token "$__osc7501_split_post" "__osc7501_prompt_command"
                __osc7501_split_post="$__osc7501_reply"
            fi
        fi
        if (( __osc7501_split_found )); then
            [ -n "$__osc7501_split_pre" ] && __osc7501_ext_pre+=("$__osc7501_split_pre")
            [ -n "$__osc7501_split_post" ] && __osc7501_ext_post+=("$__osc7501_split_post")
            __osc7501_saw_wrapper=1
        elif [ -n "$__osc7501_split_pre" ]; then
            if (( __osc7501_saw_wrapper )); then
                __osc7501_ext_post+=("$__osc7501_split_pre")
            else
                __osc7501_ext_pre+=("$__osc7501_split_pre")
            fi
        fi
    done

    local -a __osc7501_snapshot=()
    local -a __osc7501_existing_exposed=()
    (( ${#__osc7501_ext_post[@]} > 0 )) && __osc7501_has_ext_post=1
    local __osc7501_entry=""
    for __osc7501_entry in ${__OSC7501_USER_PROMPT_COMMANDS[@]+"${__OSC7501_USER_PROMPT_COMMANDS[@]}"}; do
        [ -z "$__osc7501_entry" ] && continue
        __osc7501_snapshot+=("$__osc7501_entry")
        if (( __OSC7501_IS_SSH )); then
            case "$__osc7501_entry" in
                *__it_shellinteg_prompt*)
                    [ -n "${__IT_SHELLINTEG_USER_PC:-}" ] && __osc7501_existing_exposed+=("${__IT_SHELLINTEG_USER_PC}")
                    continue
                    ;;
            esac
        fi
        __osc7501_existing_exposed+=("$__osc7501_entry")
    done

    local -a __osc7501_exposed=(
        ${__osc7501_ext_pre[@]+"${__osc7501_ext_pre[@]}"}
        ${__osc7501_existing_exposed[@]+"${__osc7501_existing_exposed[@]}"}
        ${__osc7501_ext_post[@]+"${__osc7501_ext_post[@]}"}
    )

    if (( ${#__osc7501_snapshot[@]} == 0 && ${#__osc7501_exposed[@]} == 0 )); then
        return
    fi

    # Expose user hooks with the active wrapper last so one-shot installers see real hooks
    # and SIGINT unwinding mid-hook leaves the shell able to recover at the next redraw.
    if (( ! __osc7501_readonly_pc )); then
        __OSC7501_ACTIVE_EXPOSED=1
        builtin unset PROMPT_COMMAND
        if (( ${#__osc7501_exposed[@]} == 0 )); then
            PROMPT_COMMAND="$__osc7501_active_wrapper"
        elif (( ${#__osc7501_exposed[@]} == 1 )) || \
             (( ${BASH_VERSINFO[0]:-0} < 5 )) || \
             { (( ${BASH_VERSINFO[0]:-0} == 5 )) && (( ${BASH_VERSINFO[1]:-0} < 1 )); }; then
            local __osc7501_joined=""
            for __osc7501_entry in "${__osc7501_exposed[@]}" "$__osc7501_active_wrapper"; do
                [ -n "$__osc7501_joined" ] && __osc7501_joined+=$'\n'
                __osc7501_joined+="$__osc7501_entry"
            done
            PROMPT_COMMAND="$__osc7501_joined"
        else
            PROMPT_COMMAND=("${__osc7501_exposed[@]}" "$__osc7501_active_wrapper")
        fi
    fi

    for __osc7501_entry in ${__osc7501_snapshot[@]+"${__osc7501_snapshot[@]}"}; do
        local __osc7501_eval_target="$__osc7501_entry"
        if (( __OSC7501_IS_SSH )); then
            case "$__osc7501_entry" in
                *__it_shellinteg_prompt*) __osc7501_eval_target="${__IT_SHELLINTEG_USER_PC:-}" ;;
            esac
        fi
        if [ -n "$__osc7501_eval_target" ]; then
            if (( __osc7501_errexit_after_hooks )); then
                builtin set -e
                (( __osc7501_xtrace_after_hooks )) && { builtin set -x; } 2>/dev/null
                builtin eval "if ${__osc7501_status_restore}; then builtin eval \"\$__osc7501_eval_target\"; else builtin eval \"\$__osc7501_eval_target\"; fi"
            else
                (( __osc7501_xtrace_after_hooks )) && { builtin set -x; } 2>/dev/null
                builtin eval "${__osc7501_status_restore}"$'\n'"${__osc7501_eval_target}"
            fi
        fi
        case "${-:-}" in
            *e*) __osc7501_errexit_after_hooks=1; builtin set +e ;;
            *) __osc7501_errexit_after_hooks=0 ;;
        esac
        case "${-:-}" in
            *x*) __osc7501_xtrace_after_hooks=1; { builtin set +x; } 2>/dev/null ;;
            *) __osc7501_xtrace_after_hooks=0 ;;
        esac
    done

    __OSC7501_ACTIVE_EXPOSED=0
    if (( ! __osc7501_readonly_pc )) && ! __osc7501_is_readonly_var PROMPT_COMMAND; then
        __osc7501_harvest_prompt_commands "$__osc7501_inside_native"
        builtin unset PROMPT_COMMAND
        PROMPT_COMMAND="$__osc7501_active_wrapper"
    fi
}

__osc7501_prompt_command() {
    local __osc7501_exit_code=$? __osc7501_pipe_status=("${PIPESTATUS[@]}")
    local __osc7501_had_xtrace=0 __osc7501_had_errexit=0
    case "${-:-}" in
        *x*)
            __osc7501_had_xtrace=1
            { builtin set +x; } 2>/dev/null
            ;;
    esac
    case "${-:-}" in
        *e*)
            __osc7501_had_errexit=1
            builtin set +e
            ;;
    esac
    # Derive re-entrancy from the active call stack rather than a global flag so
    # SIGINT unwinding never leaves the wrapper permanently disabled.
    local __osc7501_frame_index=0
    local __osc7501_frame=""
    for __osc7501_frame in ${FUNCNAME[@]+"${FUNCNAME[@]}"}; do
        if (( __osc7501_frame_index > 0 )) && [ "$__osc7501_frame" = "__osc7501_prompt_command" ]; then
            (( __osc7501_had_xtrace )) && { builtin set -x; } 2>/dev/null
            (( __osc7501_had_errexit )) && builtin set -e
            return 0
        fi
        (( __osc7501_frame_index += 1 ))
    done

    __osc7501_get_current_milliseconds
    local __osc7501_now_milliseconds="$__osc7501_reply"
    local __osc7501_now_seconds="${SECONDS:-0}"
    local __osc7501_prefix=""
    local __osc7501_has_ext_post=0

    { __osc7501_build_status_restore "$__osc7501_exit_code" ${__osc7501_pipe_status[@]+"${__osc7501_pipe_status[@]}"}; } 2>/dev/null
    local __osc7501_status_restore="$__osc7501_reply"

    # Detect whether BashShellIntegration.h (__it_shellinteg_prompt) is calling us.
    local __osc7501_inside_native_wrapper=0
    for __osc7501_frame in ${FUNCNAME[@]+"${FUNCNAME[@]}"}; do
        if [ "$__osc7501_frame" = "__it_shellinteg_prompt" ]; then
            __osc7501_inside_native_wrapper=1
            break
        fi
    done

    local __osc7501_has_native_wrapper=0
    if (( ! __osc7501_inside_native_wrapper )) && (( __OSC7501_IS_LOCAL_IT )); then
        local __osc7501_entry=""
        for __osc7501_entry in ${__OSC7501_USER_PROMPT_COMMANDS[@]+"${__OSC7501_USER_PROMPT_COMMANDS[@]}"}; do
            case "$__osc7501_entry" in
                *__it_shellinteg_prompt*) __osc7501_has_native_wrapper=1; break ;;
            esac
        done
    fi

    # If shopt -u promptvars is turned off mid-session, strip our PS0 snippet so
    # Bash stops printing literal expansion syntax before each command, and
    # restore it if promptvars is re-enabled later in the session.
    if ! shopt -q promptvars 2>/dev/null; then
        if [ -n "${__OSC7501_PS0_SNIPPET:-}" ] && ! __osc7501_is_readonly_var PS0; then
            case "${PS0:-}" in
                *"$__OSC7501_PS0_SNIPPET"*)
                    PS0="${PS0//"$__OSC7501_PS0_SNIPPET"/}"
                    __OSC7501_PS0_STRIPPED_FOR_PROMPTVARS=1
                    ;;
            esac
        fi
    elif (( ${__OSC7501_PS0_STRIPPED_FOR_PROMPTVARS:-0} )); then
        __OSC7501_PS0_STRIPPED_FOR_PROMPTVARS=0
        if [ -n "${__OSC7501_PS0_SNIPPET:-}" ] && ! __osc7501_is_readonly_var PS0; then
            case "${PS0:-}" in
                *"__osc7501_preexec_status"*) ;;
                *) PS0="${__OSC7501_PS0_SNIPPET}${PS0:-}" ;;
            esac
        fi
    fi

    local __osc7501_fast_working_pending=0
    local __osc7501_recorded_exit="$__osc7501_exit_code"

    # Silence stderr on internal locale-C helpers so hosts lacking the user's forwarded
    # LC_ALL do not print repeated `setlocale: cannot change locale` warnings per prompt.
    {
        if (( ! __OSC7501_PROMPT_INITIALIZED )); then
            __OSC7501_PROMPT_INITIALIZED=1
        elif (( __OSC7501_COMMAND_RAN )); then
            __osc7501_resolve_current_command "$__OSC7501_PREVIOUS_HISTORY" "$__OSC7501_PS0_HISTORY" "$__OSC7501_PS0_HISTORY"
            if (( ! __osc7501_skip && __osc7501_exit_code == 0 && __OSC7501_FIRST_PS0_HISTORY > __OSC7501_PREVIOUS_HISTORY && __OSC7501_FIRST_PS0_HISTORY < __OSC7501_PS0_HISTORY )); then
                local __osc7501_final_label="$__osc7501_label"
                local __osc7501_probe_history="$__OSC7501_FIRST_PS0_HISTORY"
                local __osc7501_probe_steps=0
                local __osc7501_picked_label=""
                while (( __osc7501_probe_history < __OSC7501_PS0_HISTORY && __osc7501_probe_steps < 16 )); do
                    __osc7501_resolve_current_command "$__OSC7501_PREVIOUS_HISTORY" "$__osc7501_probe_history" "$__osc7501_probe_history"
                    if (( ! __osc7501_skip && __osc7501_has_non_setup )); then
                        __osc7501_picked_label="$__osc7501_label"
                        break
                    fi
                    (( __osc7501_probe_history += 1 ))
                    (( __osc7501_probe_steps += 1 ))
                done
                __osc7501_is_comment_only=0
                __osc7501_skip=0
                if [ -n "$__osc7501_picked_label" ]; then
                    __osc7501_label="$__osc7501_picked_label"
                else
                    __osc7501_label="$__osc7501_final_label"
                fi
            fi
            if (( ! __osc7501_skip )); then
                local __osc7501_elapsed_milliseconds=0
                if (( __OSC7501_START_MILLISECONDS > 0 )) && (( __osc7501_now_milliseconds >= __OSC7501_START_MILLISECONDS )); then
                    __osc7501_elapsed_milliseconds=$(( __osc7501_now_milliseconds - __OSC7501_START_MILLISECONDS ))
                else
                    __osc7501_elapsed_milliseconds=$(( (__osc7501_now_seconds - __OSC7501_START_SECONDS) * 1000 ))
                fi
                (( __osc7501_elapsed_milliseconds < 0 )) && __osc7501_elapsed_milliseconds=0

                __osc7501_get_minimum_done_seconds
                local __osc7501_minimum_done_seconds="$__osc7501_reply"

                if __osc7501_is_cancel_signal_exit "$__osc7501_exit_code"; then
                    __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
                elif (( __osc7501_exit_code != 0 )); then
                    __osc7501_encode_status_message "$__osc7501_label (exit $__osc7501_exit_code)"
                    local __osc7501_message_field=""
                    [ -n "$__osc7501_reply" ] && __osc7501_message_field=":msg=$__osc7501_reply"
                    __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;app=bash:state=error${__osc7501_message_field}${__OSC7501_BELL}"
                elif (( __osc7501_elapsed_milliseconds >= __osc7501_minimum_done_seconds * 1000 )); then
                    local __osc7501_whole_seconds=$(( __osc7501_elapsed_milliseconds / 1000 ))
                    local __osc7501_done_message="$__osc7501_label"
                    if (( __osc7501_whole_seconds >= 60 )); then
                        local __osc7501_formatted_duration=""
                        builtin printf -v __osc7501_formatted_duration '%dm %02ds' $(( __osc7501_whole_seconds / 60 )) $(( __osc7501_whole_seconds % 60 ))
                        __osc7501_done_message="$__osc7501_label ($__osc7501_formatted_duration)"
                    elif (( __osc7501_whole_seconds >= 1 )); then
                        __osc7501_done_message="$__osc7501_label (${__osc7501_whole_seconds}s)"
                    fi
                    __osc7501_encode_status_message "$__osc7501_done_message"
                    local __osc7501_message_field=""
                    [ -n "$__osc7501_reply" ] && __osc7501_message_field=":msg=$__osc7501_reply"
                    __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;app=bash:state=done${__osc7501_message_field}${__OSC7501_BELL}"
                else
                    __osc7501_fast_working_pending=1
                fi
                # Fast successful commands (< minimum_done_seconds) rely on OSC 133;A to clear
                # transient shell working state without erasing app-reported results.
            fi
        else
            local __osc7501_current_history="${HISTCMD:-0}"
            if (( __osc7501_current_history > __OSC7501_PREVIOUS_HISTORY )); then
                if __osc7501_is_cancel_signal_exit "$__osc7501_exit_code"; then
                    # Ctrl+C on a PS2 continuation line (or unclosed quote) records history and exits 130 without PS0.
                    __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
                elif __osc7501_read_last_history_line; then
                    __osc7501_classify_line "$__osc7501_reply"
                    if (( ! __osc7501_is_comment_only )); then
                        if (( __osc7501_exit_code == 2 && __osc7501_exit_code != __OSC7501_PREVIOUS_EXIT_CODE )); then
                            # Syntax errors (e.g. `claude )`) advance history and set $?=2 without running PS0.
                            __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
                            __osc7501_encode_status_message "Command (exit $__osc7501_exit_code)"
                            local __osc7501_message_field=""
                            [ -n "$__osc7501_reply" ] && __osc7501_message_field=":msg=$__osc7501_reply"
                            __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;app=bash:state=error${__osc7501_message_field}${__OSC7501_BELL}"
                        else
                            # Print-only history expansions (e.g. `!!:p`) followed by an empty prompt clear retained results.
                            __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
                            __osc7501_recorded_exit=0
                        fi
                    fi
                fi
            else
                # Empty prompt submission or Readline Ctrl+C clears any retained result.
                __osc7501_prefix+="${__OSC7501_ESCAPE}]7501;state=clear${__OSC7501_BELL}"
            fi
        fi
    } 2>/dev/null

    __OSC7501_COMMAND_RAN=0
    __OSC7501_FIRST_PS0_HISTORY=0
    __OSC7501_START_MILLISECONDS=0
    local __osc7501_xtrace_after_hooks="$__osc7501_had_xtrace"
    local __osc7501_errexit_after_hooks="$__osc7501_had_errexit"

    if (( __osc7501_inside_native_wrapper )); then
        [ -n "$__osc7501_prefix" ] && builtin printf '%s' "$__osc7501_prefix"
        __osc7501_run_user_prompt_commands 1 "$__osc7501_status_restore" "$__osc7501_had_xtrace" "$__osc7501_had_errexit"
        __OSC7501_PREVIOUS_HISTORY="${HISTCMD:-0}"
        __OSC7501_PREVIOUS_EXIT_CODE="$__osc7501_recorded_exit"
        (( __osc7501_xtrace_after_hooks )) && { builtin set -x; } 2>/dev/null
        (( __osc7501_errexit_after_hooks )) && builtin set -e
        if (( __osc7501_has_ext_post && ! __osc7501_errexit_after_hooks )); then
            return "$__osc7501_exit_code"
        fi
        return 0
    fi

    if (( __osc7501_has_native_wrapper )); then
        [ -n "$__osc7501_prefix" ] && builtin printf '%s' "$__osc7501_prefix"
        __osc7501_run_user_prompt_commands 0 "$__osc7501_status_restore" "$__osc7501_had_xtrace" "$__osc7501_had_errexit"
        if ! __osc7501_is_readonly_var PS1; then
            case "${PS1:-}" in
                *"$__OSC7501_PROMPT_SUFFIX") ;;
                *) PS1="${PS1:-}${__OSC7501_PROMPT_SUFFIX}" ;;
            esac
        fi
        __OSC7501_PREVIOUS_HISTORY="${HISTCMD:-0}"
        __OSC7501_PREVIOUS_EXIT_CODE="$__osc7501_recorded_exit"
        (( __osc7501_xtrace_after_hooks )) && { builtin set -x; } 2>/dev/null
        (( __osc7501_errexit_after_hooks )) && builtin set -e
        if (( __osc7501_has_ext_post && ! __osc7501_errexit_after_hooks )); then
            return "$__osc7501_exit_code"
        fi
        return 0
    fi

    # Standalone mode (SSH or Local IT without BashShellIntegration.h).
    if (( __OSC7501_IS_LOCAL_IT )); then
        __osc7501_prefix+="${__OSC7501_ESCAPE}]133;D;${__osc7501_exit_code}${__OSC7501_BELL}"
    fi
    [ -n "$__osc7501_prefix" ] && builtin printf '%s' "$__osc7501_prefix"

    local __osc7501_ps1_readonly=0
    if __osc7501_is_readonly_var PS1; then
        __osc7501_ps1_readonly=1
    else
        case "${PS1:-}" in
            *"$__OSC7501_PROMPT_SUFFIX") PS1="${PS1%"$__OSC7501_PROMPT_SUFFIX"}" ;;
        esac
    fi

    __osc7501_run_user_prompt_commands 0 "$__osc7501_status_restore" "$__osc7501_had_xtrace" "$__osc7501_had_errexit"

    if (( ! __osc7501_ps1_readonly )) && ! __osc7501_is_readonly_var PS1; then
        case "${PS1:-}" in
            *"$__OSC7501_PROMPT_SUFFIX") ;;
            *) PS1="${PS1:-}${__OSC7501_PROMPT_SUFFIX}" ;;
        esac
    fi

    if (( __OSC7501_IS_LOCAL_IT )); then
        if ! { __osc7501_has_control_bytes "${PWD:-}"; } 2>/dev/null; then
            builtin printf '%s]9;9;%s%s' "$__OSC7501_ESCAPE" "${PWD:-}" "$__OSC7501_BELL"
        fi
        if [ -n "${WSL_DISTRO_NAME:-}" ]; then
            builtin printf '%s]9001;ShellType;wsl:%s;%s%s' "$__OSC7501_ESCAPE" "$WSL_DISTRO_NAME" "${BASH_VERSION:-}" "$__OSC7501_BELL"
        else
            builtin printf '%s]9001;ShellType;bash;%s%s' "$__OSC7501_ESCAPE" "${BASH_VERSION:-}" "$__OSC7501_BELL"
        fi
    fi

    case "${PS1:-}" in
        *"$__OSC7501_PROMPT_SUFFIX")
            builtin printf '%s]133;A%s' "$__OSC7501_ESCAPE" "$__OSC7501_BELL"
            ;;
        *)
            if (( __osc7501_fast_working_pending )); then
                builtin printf '%s]7501;state=clear%s' "$__OSC7501_ESCAPE" "$__OSC7501_BELL"
            fi
            ;;
    esac

    __OSC7501_PREVIOUS_HISTORY="${HISTCMD:-0}"
    __OSC7501_PREVIOUS_EXIT_CODE="$__osc7501_recorded_exit"
    (( __osc7501_xtrace_after_hooks )) && { builtin set -x; } 2>/dev/null
    (( __osc7501_errexit_after_hooks )) && builtin set -e
    if (( __osc7501_has_ext_post && ! __osc7501_errexit_after_hooks )); then
        return "$__osc7501_exit_code"
    fi
    return 0
}

__osc7501_existing_ps0="${PS0:-}"
__OSC7501_PS0_SNIPPET='$(__osc7501_preexec_status "${__OSC7501_PREVIOUS_HISTORY:-0}" "${HISTCMD:-0}" "${__OSC7501_COMMAND_RAN:-0}")${__OSC7501_ANCHOR:$((${__OSC7501_COMMAND_RAN:-0}?0:(__OSC7501_FIRST_PS0_HISTORY=${HISTCMD:-0},__OSC7501_START_SECONDS=${SECONDS:-0},__OSC7501_START_MILLISECONDS=${EPOCHREALTIME:+10#${EPOCHREALTIME%[.,]*}*1000+10#${EPOCHREALTIME#*[.,]}/1000}+0),__OSC7501_COMMAND_RAN=1,__OSC7501_PS0_HISTORY=${HISTCMD:-0},0)):0}'
case "$__osc7501_existing_ps0" in
    *"__osc7501_preexec_status"*) ;;
    *) PS0="${__OSC7501_PS0_SNIPPET}${__osc7501_existing_ps0}" ;;
esac
builtin unset __osc7501_existing_ps0

builtin unset PROMPT_COMMAND
PROMPT_COMMAND=__osc7501_prompt_command
