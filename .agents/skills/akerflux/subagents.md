# Akerflux subagents

Use this workflow only when the user asks for subagents or accepts your suggestion to use them; for large tasks, suggest them first. These are Akerflux chats that can run on different ACP connectors. Use `"$AKERFLUX_CLI"` in place of `akerflux` if the executable is outside PATH.

## Capabilities

- Spawn: `akerflux --json subagents create`.
- Delegate: `akerflux --json subagents send`.
- Stop: `akerflux --json subagents stop THREAD_ID` cancels one child's active turn. `akerflux --json subagents stop --all` cancels all running direct children and returns a result for each child. Children keep their session and transcript; a later `send` continues them. A stop issued by the child owner sends no update to that same owner.
- Wait/subscribe: each finished child turn wakes you with a host `[Akerflux] Subagent update` prompt (queued while busy, with results coalesced), or block in-turn with `akerflux --json subagents wait THREAD_ID... --timeout SECONDS`.
- Read: `akerflux --json subagents read THREAD_ID`.
- Delete/cleanup: `akerflux --json subagents delete THREAD_ID` and `akerflux --json subagents list`.

## Hierarchy

Depth is at most 1: children cannot create their own subagents (enforced in `create_subagent`). The parent keeps orchestration; never delegate orchestration to a child.

## Interview the user

Before creating any child, ask once, in one compact message. Carry forward what the user already said and ask only for what is missing:

1. Roles and structure: how many developers, parallel or sequential work, and which task each role owns.
2. For each role: connector, provider (only for multi-provider harnesses such as OpenCode; skip for single-provider connectors), exact model, and effort.
3. Reviewer: either the parent itself (offer this as an option) or a separate reviewer child with its own connector/provider/model/effort. Developers never review their own work.

Run `akerflux --json catalog --group subagents` and `akerflux --json subagents connectors`; tell the user which connectors are enabled. Ask for task context, boundaries, and expected result if missing. Do not create a child until the missing per-role choices are confirmed.

## Discover exact IDs

Connectors do not list models or effort levels. The adapter advertises them per session in `akerflux --json subagents read THREAD_ID` under `config.options` (IDs `model`, `effort`, and `mode`; each has `control.current` and `control.choices[].value`). Match loosely named models such as "deepseek 1017" against those exact choices. Before the real children, create a probe child with only `--model` (or no options), read its `config.options` to learn the exact model and effort IDs, then delete the probe. Effort levels depend on the model; some models have no effort option, and without `--effort` a session may start at its lowest level.

## Run the workflow

1. Follow the user's orchestration; if none was given, propose one (for implementation work, developer → reviewer → developer is one option). Create each child with `akerflux --json subagents create CONNECTOR_ID "Role" --model MODEL_ID --effort EFFORT_ID`, always passing `--model` with `--effort` when the model offers effort and `--model` alone when it does not. Send a self-contained assignment with `akerflux --json subagents send THREAD_ID "Assignment"`; send only the context that role needs.
2. After each create, confirm `config.options` shows the requested model and effort and that the transcript has no error message. A create error appears asynchronously in the child transcript, not in the create response.
3. Read results with `akerflux --json subagents read THREAD_ID`. After sending assignments you may end your turn and continue when woken automatically, or block inside the turn with `akerflux --json subagents wait THREAD_ID... --timeout SECONDS`; it returns when every listed child is no longer running or cancelling and exits non-zero on timeout with current states. Do not poll or run `watch` loops. A `stopped by the user` update means the user stopped that child: wait for the user's instructions and do not resend or recreate it on your own. A `stopped by the agent` update means another agent issued the stop; read the child and follow the current owner's instructions.
4. Read and review each result, then send fixes to the same child. Only report back when the orchestrated work is done or a decision from the user is genuinely needed. For follow-ups of the same task, send another prompt to the same child. Do not give a child a different topic: it keeps one topic (its assignment plus fixes and follow-ups of that same work), so create a new subagent for additional work after confirming roles with the user. There is no operation to change an existing child's model or effort, so create a new child instead. If a model is rejected, read the reported options and confirm any change with the user.
5. Capture the results you need in the parent chat and delete each child with `akerflux --json subagents delete THREAD_ID` when the work completes or is abandoned. Use `akerflux --json subagents list` to check for leftovers. Stopping the parent cancels only the parent's current turn. Its children keep running, and their updates remain in the parent's paused queue until an explicit send resumes dispatch.

Keep the inherited grant private. The user can read or delete a child in Akerflux. Avoid assuming a child still exists after the user stops or deletes a chat.
