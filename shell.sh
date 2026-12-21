# Source this from your ~/.zshrc or ~/.bashrc, from wherever this checkout is:
#
#   source ~/src/bottle/shell.sh
#
# It's all there is to installing bottle-vm, curate, and folio. It puts their bin/ on your PATH,
# and wraps folio in a function that lets its menu leave you in the directory you picked. A process
# can't change its parent shell's directory, so folio writes the directory to $FOLIO_CD_FILE, and
# the function moves your shell there once folio has gone. Nothing here runs folio, so a new shell
# starts as fast as ever, and `git pull` updates it.

# The checkout's bin/, beside this file, from the path this file was sourced by: bash says it in
# BASH_SOURCE, zsh in %x (in an eval, as bash can't read zsh's syntax).
if [ -n "${BASH_SOURCE:-}" ]; then
  _bottle_bin=${BASH_SOURCE[0]}
elif [ -n "${ZSH_VERSION:-}" ]; then
  eval '_bottle_bin=${(%):-%x}'
fi
# Through any symlinks to this file, as bin/folio finds its checkout.
while [ -L "$_bottle_bin" ]; do
  _bottle_link=$(readlink "$_bottle_bin")
  case $_bottle_link in
  /*) _bottle_bin=$_bottle_link ;;
  *) _bottle_bin=$(dirname "$_bottle_bin")/$_bottle_link ;;
  esac
done
_bottle_bin=$(cd -P "$(dirname "$_bottle_bin")/bin" && pwd)

case ":$PATH:" in
*":$_bottle_bin:"*) ;;
*) PATH="$_bottle_bin:$PATH" ;;
esac
export PATH
unset _bottle_bin _bottle_link

folio() {
  # Not `status`, which zsh keeps for itself.
  local cd_file dir code
  cd_file=$(mktemp) || return
  FOLIO_CD_FILE=$cd_file command folio "$@"
  code=$?
  dir=$(cat "$cd_file")
  rm -f "$cd_file"
  if [ -n "$dir" ]; then
    cd "$dir" || return
  fi
  return $code
}
