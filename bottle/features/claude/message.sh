# Hands Claude's session the message on stdin, and waits for a session to take it.
# bottle runs this in the bottle:
#
#   message.sh FROM SECONDS
#
# The channel that session.sh starts Claude with takes what bottle-event send queues.
exec /usr/local/bin/bottle-event send -t "$2" -f "$1"
