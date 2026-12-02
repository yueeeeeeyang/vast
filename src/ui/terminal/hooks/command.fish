function __vast_command_preexec --on-event fish_preexec
    builtin printf '\033]2;vast-shell:busy\007' >&2
    set -l line (string sub --length 1024 -- "$argv[1]" |
        string replace --all --regex '[[:cntrl:]]' ' ' |
        string replace --all '%' '%25' |
        string replace --all ';' '%3B' |
        string join ' ')
    builtin printf '\033]2;vast-command:%s\007' "$line" >&2
end
function __vast_command_postexec --on-event fish_postexec
    builtin printf '\033]2;vast-shell:ready\007' >&2
end
