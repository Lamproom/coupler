# bash completion for coupler
_coupler() {
  local cur prev
  cur="${COMP_WORDS[COMP_CWORD]}"
  prev="${COMP_WORDS[COMP_CWORD-1]}"
  local cmds="devices ls phones phone volumes drives drive watch light headset mat camera scene open connect disconnect forget trust log status doctor toggle show hide bar daemon restart help --version"
  if [[ $COMP_CWORD -eq 1 ]]; then
    COMPREPLY=($(compgen -W "$cmds" -- "$cur"))
    return
  fi
  case "${COMP_WORDS[1]}" in
    devices|ls)
      if [[ $prev == --kind ]]; then
        COMPREPLY=($(compgen -W "mouse headset keyboard controller deck lights other" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--kind --json" -- "$cur"))
      fi ;;
    volumes|drives) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
    phones) COMPREPLY=($(compgen -W "--refresh --json" -- "$cur")) ;;
    phone)
      if [[ $COMP_CWORD -eq 2 ]]; then
        COMPREPLY=($(compgen -W "mirror claim release run restart-adb" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--holder --pid --ttl --force --json" -- "$cur"))
      fi ;;
    drive)
      if [[ $COMP_CWORD -eq 2 ]]; then
        COMPREPLY=($(compgen -W "mount eject unlock lock handles" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--ro --lazy --quick --broker --stdin --json" -- "$cur"))
      fi ;;
    watch)
      if [[ $prev == --kind ]]; then
        COMPREPLY=($(compgen -W "device volume phone" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--kind --json" -- "$cur"))
      fi ;;
    status) COMPREPLY=($(compgen -W "--json" -- "$cur")) ;;
    light) COMPREPLY=($(compgen -W "on off toggle status" -- "$cur")) ;;
    headset)
      if [[ $COMP_CWORD -eq 2 ]]; then
        COMPREPLY=($(compgen -W "sidetone eq" -- "$cur"))
      elif [[ $prev == eq ]]; then
        COMPREPLY=($(compgen -W "flat bass focus smiley" -- "$cur"))
      fi ;;
    mat) COMPREPLY=($(compgen -W "auto off crimson frost amber brightness left right logo balance reset --json" -- "$cur")) ;;
    camera) COMPREPLY=($(compgen -W "reset set --json" -- "$cur")) ;;
    scene) COMPREPLY=($(compgen -W "ls --json" -- "$cur")) ;;
    open)
      if [[ $prev == --view ]]; then
        COMPREPLY=($(compgen -W "rig scenes devices camera" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--view" -- "$cur"))
      fi ;;
    log) COMPREPLY=($(compgen -W "--since --limit --json" -- "$cur")) ;;
    toggle|show)
      if [[ $prev == --tab ]]; then
        COMPREPLY=($(compgen -W "devices drives lights pair log" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--center --tab" -- "$cur"))
      fi ;;
    bar)
      if [[ $prev == --lights ]]; then
        COMPREPLY=($(compgen -W "on off" -- "$cur"))
      else
        COMPREPLY=($(compgen -W "--lights --drives" -- "$cur"))
      fi ;;
  esac
}
complete -F _coupler coupler
