use super::*;

pub(super) fn parent_operation(spec: &OperationSpec) -> bool {
    spec.group == "subagents"
        || matches!(
            spec.id,
            "system.version" | "catalog.list" | "events.subscribe" | "events.unsubscribe"
        )
}

pub(super) fn owned_child(
    controller: &Controller,
    parent: ThreadId,
    id: ThreadId,
) -> Result<&Thread, ApiError> {
    controller
        .thread(id)
        .filter(|thread| {
            thread
                .subagent
                .as_ref()
                .is_some_and(|child| child.parent == parent)
        })
        .ok_or_else(ApiError::permission_denied)
}

pub(super) fn dispatch(
    controller: &mut Controller,
    parent: ThreadId,
    operation: &str,
    params: &Params,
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
                .map(|thread| thread_summary(controller, thread))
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
            let id = controller
                .create_subagent(parent, agent, title, model, effort)
                .map_err(ApiError::invalid_state)?;
            Ok(json!({"thread": thread_summary(controller, expect_thread(controller, id)?)}))
        }
        "subagents.read" => {
            let id = thread_id(params)?;
            owned_child(controller, parent, id)?;
            thread_read(controller, id)
        }
        "subagents.send" => {
            let id = thread_id(params)?;
            owned_child(controller, parent, id)?;
            let text = params.required_str("text")?.to_owned();
            if !controller
                .send_subagent(id, text)
                .map_err(|error| ApiError::invalid_state(error.to_string()))?
            {
                return Err(ApiError::invalid_state(
                    "the child chat cannot accept a prompt",
                ));
            }
            Ok(json!({"thread": thread_summary(controller, expect_thread(controller, id)?)}))
        }
        "subagents.stop" => {
            let all = params.optional_bool("all")?.unwrap_or(false);
            if all {
                if params.optional_u64("thread")?.is_some() {
                    return Err(ApiError::invalid_params(
                        "subagents.stop accepts either thread or all, not both",
                    ));
                }
                let children = controller
                    .threads()
                    .iter()
                    .filter(|thread| {
                        thread.status == crate::domain::ThreadStatus::Running
                            && thread
                                .subagent
                                .as_ref()
                                .is_some_and(|child| child.parent == parent)
                    })
                    .map(|thread| (thread.id, thread.title.clone()))
                    .collect::<Vec<_>>();
                let mut stopped_count = 0;
                let mut results = Vec::with_capacity(children.len());
                for (id, title) in children {
                    let status_before = controller.thread_state(id);
                    if controller.stop_subagent(id, parent) {
                        stopped_count += 1;
                    }
                    results.push(json!({
                        "thread": id.get(),
                        "title": title,
                        "status_before": status_before,
                        "status_after": controller.thread_state(id)
                    }));
                }
                Ok(json!({"stopped": stopped_count, "results": results}))
            } else {
                let id = thread_id(params)?;
                owned_child(controller, parent, id)?;
                let before = expect_thread(controller, id)?.status;
                let stopped = controller.stop_subagent(id, parent);
                Ok(json!({"thread": id.get(), "status": stop_status(stopped, before)}))
            }
        }
        "subagents.delete" => {
            let id = thread_id(params)?;
            owned_child(controller, parent, id)?;
            Ok(json!({"deleted": controller.delete(id)}))
        }
        _ => Err(ApiError::method_not_found()),
    }
}
