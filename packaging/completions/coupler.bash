# bash completion for coupler
_coupler() {
  local cur prev
  cur="${COMP_WORDS[COMP_CWORD]}"
  prev="${COMP_WORDS[COMP_CWORD-1]}"
  local cmds="devices ls watch light connect disconnect forget trust log status doctor toggle show hide bar daemon restart help --version"
  if [[ $COMP_CWORD -eq 1 ]]; then
    COMPREPLY=($(compgen -W "$cmds" -- "$cur"))
    return
  fi
  case "${COMP_WORDS[1]}" in
    devices|ls)
      if [[ $prev == --kind ]]; then
        COMPREPLY=($(compgen -W "mouse headset keyboard controller lights other" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--kind --json" -- "$cur"))
      fi ;;
    watch|status) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
    light) COMPREPLY=($(compgen -W "on off toggle status" -- "$cur")) ;;
    log) COMPREPLY=($(compgen -W "--since --limit --json" -- "$cur")) ;;
    toggle|show) COMPREPLY=($(compgen -W "--center" -- "$cur")) ;;
    bar)
      if [[ $prev == --lights ]]; then
        COMPREPLY=($(compgen -W "on off" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--lights" -- "$cur"))
      fi ;;
  esac
}
complete -F _coupler coupler
