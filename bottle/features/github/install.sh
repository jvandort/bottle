#!/bin/sh
set -eu

# gh, from GitHub's apt repository, is its customizations.bottle.apt's,
# installed before this runs. The repository's signing keys are vendored,
# githubcli-archive-keyring.gpg (fingerprints 2C61 0620 1985 B60E 6C7A C873
# 23F3 D4EA 7571 6059 and its 2026 successor 7F38 BBB5 9D06 4DBC B3D8 4D72
# 5612 B364 6231 3325, per GitHub's install instructions for Debian), so builds
# don't trust a key fetched at build time.

# How this feature is authenticated, since JSON has no room for a comment:
#
#   gh and git talk to github.com over https as they always do. bottle-vm
#   terminates that TLS with a certificate from the machine's CA, which
#   the bottle trusts, for github.com, api.github.com and uploads.github.com,
#   and bottle serve puts the token in place of the stand-in on the requests that
#   present one (see bottle/src/serve/credentials). Requests that don't -- a build tool fetching a
#   release, a clone of a public repository -- go as they would from your
#   machine, anonymously: GitHub answers some of those differently, and
#   wrongly, when they carry a token.
#
#   GH_TOKEN is the credential's inject.standin, so bottle puts a fake token
#   there when it creates a bottle, and gh believes it's logged in and sends
#   it. git asks the credential helper below only when GitHub has refused it
#   without credentials (a private repository, a push), and sends what it
#   gets as Basic credentials -- the only kind GitHub's git endpoints take a
#   token in, and bottle serve replaces the password in kind. The helper gives
#   nothing where GH_TOKEN is unset, such as the bottle a login runs in.
#
# What the token can do is what a bottle can do on GitHub, which is why the
# credential asks for a fine-grained token: pushes that reach GitHub directly
# don't pass through your repo the way a bottle's lane does.

# git over ssh has no key in a bottle, and bottle serve can't attach anything to
# it, so GitHub's ssh remotes are fetched and pushed over https instead. With
# --system, since the tools feature (installed first) owns /etc/gitconfig.
git config --system url."https://github.com/".insteadOf "git@github.com:"
git config --system --add url."https://github.com/".insteadOf "ssh://git@github.com/"
git config --system credential.https://github.com.helper \
  '!f() { [ "$1" = get ] && [ -n "${GH_TOKEN:-}" ] && printf "username=x-access-token\npassword=%s\n" "$GH_TOKEN"; true; }; f'

# gh's settings for the bottle's user: https for the repos it clones, and no telemetry
home="$_REMOTE_USER_HOME"
install -d -o "$_REMOTE_USER" -g "$_REMOTE_USER" "$home/.config" "$home/.config/gh"
cat > "$home/.config/gh/config.yml" <<YAML
git_protocol: https
telemetry: disabled
YAML
chown "$_REMOTE_USER:$_REMOTE_USER" "$home/.config/gh/config.yml"
