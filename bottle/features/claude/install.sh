#!/bin/sh
set -eu

# Claude Code, from Anthropic's apt repository, and what bottle-event needs,
# are its customizations.bottle.apt's, installed before this runs. The
# repository's signing key is vendored, claude-code.asc (fingerprint 31DD DE24
# DDFA B679 F42D 7BD2 BAA9 29FF 1A7E CACE, per the Claude Code setup docs), so
# builds don't trust a key fetched at build time.

# The channel: bottle-event serve takes events into Claude's session, and gives
# it a tool to send messages to other bottles; bottle-event send is how an event
# gets in, run in the bottle by bottle serve, or by `bottle-vm exec`. It needs jq,
# inotify-tools and curl; flock is util-linux, already in the base image.
install -m 0755 bottle-event /usr/local/bin/bottle-event

# The status line under Claude's prompt, saying how much of the context window
# the session is using. It's jq's, as bottle-event is.
install -m 0755 bottle-statusline /usr/local/bin/bottle-statusline

# How this feature is authenticated, since JSON has no room for a comment:
#
#   Claude Code talks to https://api.anthropic.com as it always does. bottle-vm
#   terminates that TLS with a certificate from the machine's CA,
#   which the bottle trusts (NODE_EXTRA_CA_CERTS, set by the base image), and
#   bottle serve puts the subscription token in place of the stand-in Claude Code
#   sends (see bottle/src/serve/credentials) -- on inference, and on the organization's managed
#   settings and policy limits, which ignore ANTHROPIC_BASE_URL.
#
#   CLAUDE_CODE_OAUTH_TOKEN is the credential's inject.standin, so bottle puts
#   a fake token there when it creates a bottle, and nowhere in the image. The
#   real one is `claude setup-token`'s, run anywhere, stored with `bottle auth
#   set claude`. The stand-in is what puts Claude
#   Code in subscription-token mode, so it sends the Authorization header (and
#   the OAuth beta header the API wants with such a token) that bottle serve then
#   replaces on the way out.

# Settings for the bottle's user, so Claude starts working straight away:
# the permission mode (bypassPermissions by default: the bottle is the
# sandbox), no confirmation before bypass mode, Opus 5.6 at medium effort, a
# theme, no spinner tips, and the renderer.
#
# autoMemoryDirectory keeps Claude's auto memory in the thread's notes, which
# every bottle that bottle makes has at /notes: committed and pushed with them, and
# read in Obsidian, where under ~/.claude it was neither.
#
# attribution is empty for commits and pull requests, so Claude adds no
# Co-Authored-By trailer or "Generated with" line. What a bottle commits is
# reviewed and adopted by whoever integrates it, and the history is theirs.
#
# tui defaults to "default" rather than Claude Code's own "fullscreen".
# Fullscreen captures the mouse and copies a selection to the system clipboard
# instead of leaving it to the terminal -- via pbcopy, wl-copy, xclip or xsel,
# and OSC 52 when there are none. A bottle has none, and the OSC 52 fallback
# reaches a terminal that may not accept it (Terminal.app doesn't), so the
# selection is highlighted, copied nowhere, and silently lost.
#
# PERMISSIONMODE, THEME and TUI are the feature's options; their enums keep
# PERMISSIONMODE and TUI safe to write into JSON, THEME is checked here.
case "$THEME" in *[!a-z-]*) echo "claude: theme must be a theme name like dark, not '$THEME'" >&2; exit 1 ;; esac
home="$_REMOTE_USER_HOME"
install -d -o "$_REMOTE_USER" -g "$_REMOTE_USER" "$home/.claude"

# The channel, as a Claude Code plugin, events@bottle, from a marketplace in the
# image. Claude Code asks to confirm a channel that is only an MCP server each
# time it starts. It doesn't ask about a plugin that allowedChannelPlugins, in
# the managed settings below, allows. bottle starts Claude with the plugin's
# channel if the marketplace is here (sessions.rs).
#
# Installing the plugin needs no network. A resume keeps the install, as a
# snapshot leaves ~/.claude/plugins out. The commands also write a machine and
# user ID to ~/.claude.json and its backup, which every bottle from the image
# would share, and settings to settings.json. So the plugin is installed before
# those two files are written afresh, and the backup is deleted. Nonessential
# traffic is off as its telemetry, unsent, would be left in the image too.
marketplace=/usr/local/share/bottle/claude-plugins
install -d "$marketplace/.claude-plugin" "$marketplace/events/.claude-plugin"
cat > "$marketplace/.claude-plugin/marketplace.json" <<JSON
{
  "name": "bottle",
  "description": "Claude Code plugins for bottles",
  "owner": { "name": "bottle" },
  "plugins": [{ "name": "events", "source": "./events", "description": "Messages between bottles" }]
}
JSON
cat > "$marketplace/events/.claude-plugin/plugin.json" <<JSON
{
  "name": "events",
  "version": "1.0.0",
  "description": "Messages between bottles",
  "author": { "name": "bottle" },
  "mcpServers": {
    "events": { "command": "/usr/local/bin/bottle-event", "args": ["serve"] }
  }
}
JSON
for args in "marketplace add $marketplace" "install events@bottle"; do
  HOME="$home" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 claude plugin $args
done
rm -rf "$home/.claude/backups"
chown -R "$_REMOTE_USER:$_REMOTE_USER" "$home/.claude"

cat > "$home/.claude/settings.json" <<JSON
{
  "permissions": { "defaultMode": "$PERMISSIONMODE" },
  "model": "claude-opus-5-6",
  "effortLevel": "medium",
  "skipDangerousModePermissionPrompt": true,
  "theme": "$THEME",
  "tui": "$TUI",
  "spinnerTipsEnabled": false,
  "attribution": { "commit": "", "pr": "" },
  "autoMemoryDirectory": "/notes/memory"
}
JSON

# Claude's own state file: first-run setup done.
# No folder is trusted here. CLAUDE_CODE_SANDBOXED (containerEnv) tells Claude
# that the bottle is the sandbox, so it asks about none. Trusting / wouldn't
# do, since Claude looks for a trusted parent no higher than a git repo's root.
# The thread's checkouts are, as its session starts (bottle's sessions.rs), as
# Claude ignores a repo's own permissions.allow without that.
cat > "$home/.claude.json" <<JSON
{
  "hasCompletedOnboarding": true
}
JSON

# Claude's hooks, in its managed settings, the system's: every session's, and
# no snapshot's (a resume brings ~/.claude/settings.json back whole, from
# whenever its thread began). On every prompt, tool use and stop, the agent is
# said to be at work (bottle-event activity), for bottle serve: a while without
# that is the agent at rest. Not on SubagentStop: Claude's own subagents fire it,
# a compaction (one while idle, before the prompt cache expires, too) and the
# summary for a user who's been away, which aren't work, and a subagent of the
# agent's is at work in its tool uses already.
#
# The status line is there too, so a thread begun before it was has it once
# resumed. Claude doesn't set the terminal's title, from what the conversation's
# about: bottle sets it to the thread's name as it attaches.
#
# So is the channel's plugin (above): its marketplace, that it's enabled, and
# that it may be a channel. allowedChannelPlugins replaces Anthropic's own list,
# so no other plugin's channel is allowed.
install -d /etc/claude-code
command='{ "type": "command", "command": "/usr/local/bin/bottle-event activity", "timeout": 5 }'
cat > /etc/claude-code/managed-settings.json <<JSON
{
  "statusLine": { "type": "command", "command": "/usr/local/bin/bottle-statusline" },
  "env": { "CLAUDE_CODE_DISABLE_TERMINAL_TITLE": "1" },
  "extraKnownMarketplaces": { "bottle": { "source": { "source": "directory", "path": "$marketplace" } } },
  "enabledPlugins": { "events@bottle": true },
  "allowedChannelPlugins": [{ "marketplace": "bottle", "plugin": "events" }],
  "hooks": {
    "UserPromptSubmit": [{ "hooks": [$command] }],
    "PreToolUse": [{ "matcher": "*", "hooks": [$command] }],
    "PostToolUse": [{ "matcher": "*", "hooks": [$command] }],
    "Stop": [{ "hooks": [$command] }]
  }
}
JSON

# Claude's user instructions are bottle's context for the agent, which bottle
# writes to ~/BOTTLE.md when it creates the bottle.
ln -sfn "$home/BOTTLE.md" "$home/.claude/CLAUDE.md"

# Claude's rules are the rules/ of the notes a thread shares (bottle's
# notes.rs): each repo's and the global. A rule loads with every session, or,
# with paths:, when a file it names is read. The repos' are linked to as a
# session starts, as where they are depends on the thread (sessions.rs). A
# bottle without the global (a sidecar) has a link to nothing, which Claude
# passes over.
install -d -o "$_REMOTE_USER" -g "$_REMOTE_USER" "$home/.claude/rules"
ln -sfn /global-notes/rules "$home/.claude/rules/global"
chown -h "$_REMOTE_USER:$_REMOTE_USER" "$home/.claude/settings.json" "$home/.claude.json" "$home/.claude/CLAUDE.md" \
  "$home/.claude/rules/global"
