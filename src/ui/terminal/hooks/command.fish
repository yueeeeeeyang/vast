function __vast_command_preexec --on-event fish_preexec
    set -l line (string sub --length 1024 -- "$argv[1]" |
        string replace --all --regex '[[:cntrl:]]' ' ' |
        string replace --all '%' '%25' |
        string replace --all ';' '%3B' |
        string join ' ')
    builtin printf '\033]2;vast-command:%s\007' "$line" >&2
end
