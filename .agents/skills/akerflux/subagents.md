# Akerflux subagents

Use this workflow only when the user explicitly asks for subagents. These are Akerflux chats that can run on different ACP connectors. Use `"$AKERFLUX_CLI"` in place of `akerflux` if the executable is outside PATH.

1. Run `akerflux --json catalog --group subagents` and `akerflux --json subagents connectors`. Tell the user which connectors are enabled. Ask them to choose or approve the connector and model for each role, including whether to use the connector's default model. Ask for the task context, boundaries and expected result if the user has not supplied them. Carry forward any choices the user has already made.
2. Follow the user's orchestration. If they did not specify one, propose a workflow suited to the task. For implementation work, one option is developer → reviewer → developer for requested fixes. Wait for the user to confirm the missing choices before starting any child chat.
3. Use a connector ID from the connector list. Create a child with `akerflux --json subagents create CONNECTOR_ID "Role" --model MODEL_ID --effort EFFORT_ID`. Omit either flag to use the connector's default for it. Send a self-contained assignment with `akerflux --json subagents send THREAD_ID "Assignment"`. Send only the context that role needs.
4. Read results with `akerflux --json subagents read THREAD_ID`. Use `akerflux --json subagents watch THREAD_ID` with a bounded timeout to follow changes. For follow-up work, send another prompt to the same child. If a model is rejected, read the reported options and confirm any change with the user.
5. Capture the results you need in the parent chat and delete each child you created with `akerflux --json subagents delete THREAD_ID` when the work completes or is abandoned. Use `akerflux --json subagents list` to check for leftovers. If the user stopped the parent, its children have also been stopped. Clean up the stopped chats when the user resumes or finishes the task.

Keep the inherited grant private. The user can read or delete a child in Akerflux. Avoid assuming a child still exists after the user stops or deletes a chat.
