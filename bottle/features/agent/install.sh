#!/bin/sh
set -eu

# What agents share, so each agent's feature depends on this one. bottle-event
# send is how an event gets in, run in the bottle by bottle serve, or by
# `bottle vm exec`. bottle-event serve takes events into the agent's session, and
# gives the agent tools, such as one to send messages to other bottles. It's an
# MCP server, and it forwards events as Claude Code's channels take them.
# bottle-event activity says the agent is at work. Running serve and activity is
# for the agent's own feature to set up. They need jq, inotify-tools and curl,
# this feature's customizations.bottle.apt's. flock is util-linux, already in the
# base image.
install -m 0755 bottle-event /usr/local/bin/bottle-event
