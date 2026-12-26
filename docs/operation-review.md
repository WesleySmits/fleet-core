# Reviewing a change from a client

Use `fleet services stop NAME --review --json` or `fleet tools update NAME --review --json`
with the intended target. This returns `fleet.operation-review` 1.0 without executing the
operation, even for a container that can be restarted. The data contains the ordinary
proposal, the question to show and its approval code. Both question and approval_code
are null when nothing can be approved. Check refusals even on a partial proposal.

Show the question, affected computer, refusals and consequences. Only after explicit
confirmation, repeat the same request with `--yes CODE` instead of `--review`. Fleet
rebuilds the proposal and checks the code against the current question. A changed
question requires a new review. Never retry a lost response automatically.
