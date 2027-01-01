# Starts Claude, or carries on with the thread's conversation if it has one.
# bottle sends this to the bottle as a session starts, and it runs at the
# thread's first checkout:
#
#   session.sh NAME=RULES... -- CHECKOUT...

# Each set of rules is linked to in ~/.claude/rules, by its name.
while [ "$1" != -- ]; do
  ln -sfn "${1#*=}" "$HOME/.claude/rules/${1%%=*}" 2>/dev/null
  shift
done
shift

# Each checkout is recorded as trusted. CLAUDE_CODE_SANDBOXED keeps Claude from
# asking about any, but without the record Claude still ignores the
# permissions.allow of a repo's own .claude/settings.json, and says so.
config="$HOME/.claude.json"
if jq 'reduce $ARGS.positional[] as $d (.; .projects[$d].hasTrustDialogAccepted = true)' \
  "$config" --args "$@" >"$config.new" 2>/dev/null; then
  mv "$config.new" "$config"
else
  rm -f "$config.new"
fi

# Claude keeps a directory's conversations under its path, all but letters and
# digits made -s.
set --
if ls "$HOME/.claude/projects/$(pwd | sed 's|[^A-Za-z0-9]|-|g')"/*.jsonl >/dev/null 2>&1; then
  set -- --continue
fi

# The channel, so events and other bottles' messages reach the session. It's a
# plugin that the managed settings allow.
exec claude "$@" --channels plugin:events@bottle
