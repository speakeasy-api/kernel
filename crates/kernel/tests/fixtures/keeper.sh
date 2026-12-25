# One ACP turn. Leave its prompt unanswered until the next viewer cancels it.
set -eu
printf '%s
' "$$" >> launches
receive() {
    IFS= read -r message
    printf '%s
' "$message" >> requests
}
receive
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":2,"info":{"name":"fixture"},"capabilities":{"session":{"resume":{}}}}}'
receive
echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"live"}}'
receive
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"live","update":{"sessionUpdate":"state_update","state":"running"}}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"live","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"before restart"}}}}'
echo '{"jsonrpc":"2.0","id":"ask","method":"session/request_permission","params":{"sessionId":"live","title":"Edit","options":[{"optionId":"once","kind":"allow_once"}]}}'
receive
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"live","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"after approval"}}}}'
receive
echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}'
echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"live","update":{"sessionUpdate":"state_update","state":"idle"}}}'
# Explicit disconnect sends a final session/cancel. Exit without waiting for a kill.
IFS= read -r message || exit 0
