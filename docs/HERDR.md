# Herdr integration

The existing Herdr setup is the primary user interface. Do not introduce a
second terminal multiplexer or a mandatory web app.

Official documentation:
- https://herdr.dev/tui/docs/agent-automation/
- https://herdr.dev/tui/docs/agents/

Investigate the installed version's supported commands and machine-readable
output. The documented automation surfaces include workspace/tab/pane
management, agent start, agent prompt, agent wait, and terminal output access.

## Implementation plan

1. Probe capability availability and record the Herdr version.
2. Create a dedicated workspace with a coordinator pane and one pane per agent.
3. Start or attach to authorized native CLI sessions; verify model identity.
4. Send identical independent prompts in separate work directories.
5. Collect structured artifacts, validate them, and commit them once.
6. Wait for the submission barrier before dispatching blind packets.
7. Keep approval requests visible; do not auto-approve blocked agents.
8. Persist pane-to-job mappings; reconcile on restart.
9. Expose human-controlled cancellation and resumable state.

Do not parse terminal scrollback as authoritative structured data if provider
output files or a stable machine-readable protocol are available. If Herdr
cannot provide trustworthy process lifecycle information, use headless agents as
an optional backend while displaying coordinator status in Herdr.

The current scaffold deliberately makes no assumptions about exact CLI flags.
