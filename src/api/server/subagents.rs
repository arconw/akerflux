use super::*;
use crate::domain::{Message, MessageKind, MessageOrigin};

pub(super) fn parent_operation(spec: &OperationSpec) -> bool {
    spec.group == "subagents"
        || matches!(
            spec.id,
            "system.version"
                | "catalog.list"
                | "events.unsubscribe"
                | "skills.list"
                | "skills.show"
        )
}

fn subagent_thread(controller: &Controller, id: ThreadId) -> Result<&Thread, ApiError> {
    controller
        .thread(id)
        .filter(|thread| thread.subagent.is_some())
        .ok_or_else(ApiError::permission_denied)
}

const MESSAGE_KINDS: [(&str, MessageKind); 8] = [
    ("user", MessageKind::User),
    ("agent", MessageKind::Agent),
    ("thinking", MessageKind::Thinking),
    ("plan", MessageKind::Plan),
    ("tool", MessageKind::Tool),
    ("compacted", MessageKind::Compacted),
    ("error", MessageKind::Error),
    ("notice", MessageKind::Notice),
];
const MAX_INDEX_LINE: usize = 120;

fn message_kind(name: &str) -> Result<MessageKind, ApiError> {
    MESSAGE_KINDS
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, kind)| *kind)
        .ok_or_else(|| {
            let known = MESSAGE_KINDS.map(|(known, _)| known).join(", ");
            ApiError::invalid_params(format!("type must be one of {known}"))
        })
}

fn message_author(message: &Message) -> String {
    match (&message.origin, message.kind) {
        (Some(MessageOrigin::Agent { thread, title, .. }), _) => {
            format!("agent #{} \"{title}\"", thread.get())
        }
        (
            _,
            MessageKind::Agent | MessageKind::Thinking | MessageKind::Plan | MessageKind::Tool,
        ) => "agent".into(),
        (Some(MessageOrigin::User) | None, MessageKind::User) if !message.host => "user".into(),
        _ => "akerflux".into(),
    }
}

/// One row of the message index. It carries only the first line, so a caller
/// can scan a long chat without loading tool output.
fn message_index_json(message: &Message) -> Value {
    let text = match &message.tool {
        Some(tool) => tool.title.as_str(),
        None => message.text.as_str(),
    };
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let mut first_line = line.chars().take(MAX_INDEX_LINE).collect::<String>();
    if first_line.len() < line.len() {
        first_line.push('…');
    }
    json!({
        "message": message.id,
        "turn": message.turn,
        "type": message.kind,
        "author": message_author(message),
        "first_line": first_line,
        "chars": message.text.chars().count()
    })
}

fn add_processes(result: &mut Value, processes: &[crate::app::StartedProcess]) {
    if !processes.is_empty() {
        result["processes"] = processes
            .iter()
            .map(|process| json!({"pid": process.pid, "name": process.name}))
            .collect();
    }
}

fn team(controller: &Controller, parent: ThreadId, params: &Params) -> Result<Vec<ThreadId>, ApiError> {
    let mut members = params
        .get("threads")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|id| id.as_u64().map(ThreadId::new))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| ApiError::invalid_params("threads must be thread IDs"))?;
    members.sort_unstable();
    members.dedup();
    if members.len() < 2 {
        return Err(ApiError::invalid_params("a team needs at least two child chats"));
    }
    let own = |id: &ThreadId| {
        let child = controller.thread(*id).and_then(|chat| chat.subagent.as_ref());
        child.is_some_and(|child| child.parent == parent)
    };
    if !members.iter().all(own) {
        return Err(ApiError::invalid_state(
            "a team can contain only your own child chats",
        ));
    }
    Ok(members)
}

/// The approval target and reason for the team a parent asks for.
pub(super) fn team_request(
    controller: &Controller,
    parent: ThreadId,
    params: &Params,
) -> Result<(String, String), ApiError> {
    let members = team(controller, parent, params)?;
    let ids = members.iter().map(|id| id.get().to_string()).collect::<Vec<_>>();
    let names = members
        .iter()
        .filter_map(|id| controller.thread(*id))
        .map(|chat| format!("#{} \"{}\"", chat.id.get(), chat.title))
        .collect::<Vec<_>>();
    Ok((
        ids.join(","),
        format!(
            "Let these subagents message each other without further approval: {}.",
            names.join(", ")
        ),
    ))
}

pub(super) fn dispatch(
    controller: &mut Controller,
    parent: ThreadId,
    operation: &str,
    params: &Params,
    bulk_stop: Option<Vec<ThreadId>>,
) -> Result<Value, ApiError> {
    match operation {
        "subagents.connectors" => {
            let settings = controller.agent_settings();
            let connectors = settings.ids().filter(|id| settings.available_for_new(*id))
                .map(|id| json!({"id": id, "name": settings.name(id), "template": id.template_key()}))
                .collect::<Vec<_>>();
            Ok(json!({"connectors": connectors}))
        }
        "subagents.list" => {
            let threads = controller
                .threads()
                .iter()
                .filter(|thread| {
                    thread
                        .subagent
                        .as_ref()
                        .is_some_and(|child| child.parent == parent)
                })
                .map(|thread| {
                    let mut summary = thread_summary(controller, thread);
                    summary["parent"] = json!(parent.get());
                    summary
                })
                .collect::<Vec<_>>();
            Ok(json!({"threads": threads}))
        }
        "subagents.create" => {
            let agent = parse_agent(params.required_str("agent")?)?;
            let title = params.required_str("title")?.trim();
            if title.is_empty() {
                return Err(ApiError::invalid_params("title must not be empty"));
            }
            let model = params.optional_str("model")?.map(ToOwned::to_owned);
            let effort = params.optional_str("effort")?.map(ToOwned::to_owned);
            let settings = controller.initial_subagent_settings(parent, params.get("configuration"))
                .map_err(ApiError::invalid_params)?;
            let id = controller
                .create_configured_subagent(parent, agent, title, model, effort, settings)
                .map_err(ApiError::invalid_state)?;
            let mut summary = thread_summary(controller, expect_thread(controller, id)?);
            summary["parent"] = json!(parent.get());
            Ok(json!({"thread": summary}))
        }
        "subagents.read" => {
            let id = thread_id(params)?;
            let thread = subagent_thread(controller, id)?;
            let list = params.optional_bool("list")?.unwrap_or(false);
            let kind = params.optional_str("type")?.map(message_kind).transpose()?;
            let message = params.optional_u64("message")?;
            if (list && message.is_some()) || (kind.is_some() && !list) {
                return Err(ApiError::invalid_params(
                    "subagents.read accepts either list, with an optional type, or message",
                ));
            }
            let mut value = json!({
                "thread": { "id": id.get(), "title": thread.title },
                "state": controller.thread_state(id)
            });
            if list {
                value["messages"] = thread
                    .messages
                    .iter()
                    .filter(|message| kind.is_none_or(|kind| message.kind == kind))
                    .map(message_index_json)
                    .collect();
            } else if let Some(number) = message {
                let message = thread
                    .messages
                    .iter()
                    .find(|message| message.id.get() == number)
                    .ok_or_else(|| ApiError::not_found("message does not exist"))?;
                let read = message.id;
                value["message"] = message_json(message);
                controller.note_child_read(parent, id, Some(read));
            } else {
                value = thread_read(controller, id)?;
                controller.note_child_read(parent, id, None);
            }
            Ok(value)
        }
        "subagents.edit" => {
            let id = thread_id(params)?;
            subagent_thread(controller, id)?;
            let entry = params.required_u64("entry")?;
            let text = params.required_str("text")?;
            if text.trim().is_empty() {
                return Err(ApiError::invalid_params("text must not be empty"));
            }
            controller
                .edit_child_message(parent, id, QueueEntryId::new(entry), text)
                .map_err(ApiError::invalid_state)?;
            Ok(json!({
                "queue_entry": entry,
                "thread": thread_summary(controller, expect_thread(controller, id)?)
            }))
        }
        "subagents.team" => Ok(json!({
            "team": team(controller, parent, params)?,
            "status": "active"
        })),
        "subagents.stop" => {
            let all = params.optional_bool("all")?.unwrap_or(false);
            if all {
                if params.optional_u64("thread")?.is_some() {
                    return Err(ApiError::invalid_params(
                        "subagents.stop accepts either thread or all, not both",
                    ));
                }
                // The server selected these once from covered running subchats.
                let children = bulk_stop
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|id| {
                        controller
                            .thread(id)
                            .map(|thread| (id, thread.title.clone()))
                    })
                    .collect::<Vec<_>>();
                let mut stopped_count = 0;
                let mut first_error = None;
                let mut results = Vec::with_capacity(children.len());
                for (id, title) in children {
                    let status_before = controller.thread_state(id);
                    let stopped = controller.stop_subagent(id, parent);
                    let mut result = json!({
                        "thread": id.get(),
                        "title": title,
                        "status_before": status_before,
                        "status_after": controller.thread_state(id)
                    });
                    match stopped {
                        Ok((stopped, processes)) => {
                            stopped_count += usize::from(stopped);
                            add_processes(&mut result, &processes);
                        }
                        Err(error) => {
                            let error = ApiError::store(error);
                            result["error"] = error.to_json();
                            first_error.get_or_insert(error);
                        }
                    }
                    results.push(result);
                }
                let report = json!({"stopped": stopped_count, "results": results});
                match first_error {
                    Some(error) => Err(error.with_details(report)),
                    None => Ok(report),
                }
            } else {
                let id = thread_id(params)?;
                let title = subagent_thread(controller, id)?.title.clone();
                let before = expect_thread(controller, id)?.status;
                let status_before = controller.thread_state(id);
                let (stopped, processes) = controller
                    .stop_subagent(id, parent)
                    .map_err(ApiError::store)?;
                let mut result = json!({
                    "thread": id.get(),
                    "title": title,
                    "status_before": status_before,
                    "status_after": controller.thread_state(id)
                });
                add_processes(&mut result, &processes);
                Ok(json!({
                    "thread": id.get(),
                    "status": stop_status(stopped, before),
                    "stopped": usize::from(stopped),
                    "results": [result]
                }))
            }
        }
        "subagents.delete" => {
            let id = thread_id(params)?;
            subagent_thread(controller, id)?;
            Ok(json!({
                "deleted": controller.delete_checked(id).map_err(ApiError::store)?
            }))
        }
        _ => Err(ApiError::method_not_found()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{MessageId, ToolState, ToolStatus};
    use crate::store::Store;

    /// A child chat owned by a fresh parent, without a running adapter.
    fn family(directory: &Path) -> (Controller, ThreadId, ThreadId) {
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::Disabled)),
        );
        let parent = controller.create_thread(AgentId::OpenCode, directory);
        let connector = controller
            .create_connector(agents::ConnectorTemplate::Codex, "Fixture".into())
            .expect("enabled connector");
        let child = controller
            .create_subagent(parent, connector, "Review", None, None)
            .expect("create child");
        (controller, parent, child)
    }

    fn call(
        controller: &mut Controller,
        parent: ThreadId,
        operation: &str,
        params: Value,
    ) -> Result<Value, ApiError> {
        let params = Params::new(params).expect("params");
        dispatch(controller, parent, operation, &params, None)
    }

    #[test]
    fn read_lists_an_index_and_returns_one_message() {
        let directory = tempfile::tempdir().expect("directory");
        let (mut controller, parent, child) = family(directory.path());
        let turn = Some(TurnId::new(900));
        let row = |id, kind, text: &str| {
            Message::new(MessageId::new(id), turn, kind, text.to_owned())
        };
        let mut prompt = row(901, MessageKind::User, "Review the storage");
        prompt.origin = Some(MessageOrigin::Agent {
            thread: parent,
            title: "Release".into(),
            role: None,
            agent: "opencode".into(),
        });
        let mut tool = row(902, MessageKind::Tool, "long tool output");
        tool.tool = Some(ToolState {
            title: "cargo test".into(),
            status: ToolStatus::Completed,
            raw_input: None,
            raw_output: None,
        });
        let long = "x".repeat(MAX_INDEX_LINE + 1);
        controller.test_seed_transcript(
            child,
            vec![
                prompt,
                tool,
                row(903, MessageKind::Agent, "\n  Two problems.\nDetails"),
                row(904, MessageKind::Agent, &long),
            ],
        );
        let id = child.get();

        let all = call(&mut controller, parent, "subagents.read", json!({"thread": id, "list": true}))
            .expect("index");
        let rows = all["messages"].as_array().expect("rows");
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["author"], format!("agent #{} \"Release\"", parent.get()));
        assert_eq!(rows[1]["first_line"], "cargo test");
        assert!(!all.to_string().contains("long tool output"));

        let replies = call(
            &mut controller,
            parent,
            "subagents.read",
            json!({"thread": id, "list": true, "type": "agent"}),
        )
        .expect("agent index");
        let rows = replies["messages"].as_array().expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["message"], 903);
        assert_eq!(rows[0]["first_line"], "Two problems.");
        assert_eq!(
            rows[1]["first_line"].as_str().expect("line").chars().count(),
            MAX_INDEX_LINE + 1,
            "a cut line ends with an ellipsis"
        );

        let one = call(&mut controller, parent, "subagents.read", json!({"thread": id, "message": 903}))
            .expect("one message");
        assert_eq!(one["message"]["text"], "\n  Two problems.\nDetails");
        for (params, code) in [
            (json!({"thread": id, "message": 999}), "not_found"),
            (json!({"thread": id, "list": true, "type": "reply"}), "invalid_argument"),
            (json!({"thread": id, "type": "agent"}), "invalid_argument"),
            (json!({"thread": id, "list": true, "message": 903}), "invalid_argument"),
        ] {
            let error = call(&mut controller, parent, "subagents.read", params).expect_err("rejected");
            assert_eq!(error.machine, code);
        }
        controller.shutdown();
    }

    #[test]
    fn a_parent_edits_only_its_own_waiting_message() {
        let directory = tempfile::tempdir().expect("directory");
        let (mut controller, parent, child) = family(directory.path());
        controller.test_mark_running(child);
        let mut send = |text: &str| {
            controller
                .send_subagent_from(parent, child, text.into(), None, Vec::new(), ChildSendOptions::default())
                .expect("send")
                .queue_entry
                .expect("queued")
                .get()
        };
        let (first, second) = (send("Use staging"), send("Then report"));
        assert!(controller.send_child_from_user(child, "User note").expect("user send"));
        let user = controller.thread(child).expect("child").queue[2].id.get();
        let mut edit = |entry: u64, text: &str| {
            call(
                &mut controller,
                parent,
                "subagents.edit",
                json!({"thread": child.get(), "entry": entry, "text": text}),
            )
        };

        assert_eq!(edit(first, "Use local").expect("edit")["queue_entry"], first);
        for (entry, text, reason) in [
            (first, " ", "must not be empty"),
            (user, "Mine now", "this chat sent"),
            (user + 100, "Late", "already delivered"),
        ] {
            let error = edit(entry, text).expect_err("rejected");
            assert!(error.message.contains(reason), "{}", error.message);
        }
        let queue = &controller.thread(child).expect("child").queue;
        let texts = queue.iter().map(|entry| entry.text.as_str()).collect::<Vec<_>>();
        assert_eq!(texts, ["Use local", "Then report", "User note"]);
        assert_eq!(queue[1].id.get(), second);
        controller.shutdown();
    }

    #[test]
    fn bulk_stop_reports_every_child_when_the_chat_store_cannot_save() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        std::fs::create_dir_all(&root).expect("scratch root");
        let directory = tempfile::tempdir_in(root).expect("scratch directory");
        let state = directory.path().join("state.json");
        let mut controller = Controller::load(
            Some(Store::new(&state)),
            std::sync::Arc::new(|_| Err(agents::LaunchError::Disabled)),
        );
        let parent = controller.create_thread(AgentId::OpenCode, directory.path());
        let connector = controller
            .create_connector(agents::ConnectorTemplate::Codex, "Fixture".into())
            .expect("enabled connector");
        let children = ["First", "Second"].map(|title| {
            let child = controller
                .create_subagent(parent, connector, title, None, None)
                .expect("create child");
            assert!(
                controller
                    .send_subagent(child, "Work".into())
                    .expect("send")
            );
            assert_eq!(controller.thread_state(child), "running");
            child
        });
        controller.persist_now().expect("save fixture state");
        let saved_state = directory.path().join("saved-state.json");
        std::fs::rename(&state, &saved_state).expect("move the fixture state aside");
        std::fs::create_dir(&state).expect("block the store write");

        let params = Params::new(json!({"all": true})).expect("bulk stop params");
        let error = dispatch(
            &mut controller,
            parent,
            "subagents.stop",
            &params,
            Some(children.to_vec()),
        )
        .expect_err("each failed stop must be reported");
        assert_eq!(error.machine, "store_error");
        assert_eq!(error.details["stopped"], 0);
        let results = error.details["results"]
            .as_array()
            .expect("per-child report");
        assert_eq!(results.len(), children.len());
        for (result, child) in results.iter().zip(children) {
            assert_eq!(result["thread"], child.get());
            assert_eq!(result["status_before"], "running");
            assert_eq!(result["status_after"], "running");
            assert_eq!(result["error"]["data"]["code"], "store_error");
        }

        std::fs::remove_dir(&state).expect("unblock the store write");
        std::fs::rename(&saved_state, &state).expect("restore the fixture state");
        let report = dispatch(
            &mut controller,
            parent,
            "subagents.stop",
            &params,
            Some(children.to_vec()),
        )
        .expect("retry stops both children");
        assert_eq!(report["stopped"], 2);
        controller.shutdown();
    }
}
