use super::*;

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
            subagent_thread(controller, id)?;
            thread_read(controller, id)
        }
        "subagents.send" => {
            let id = thread_id(params)?;
            subagent_thread(controller, id)?;
            let text = params.required_str("text")?.to_owned();
            let (peer_hops, chain) =
                if let Some((hops, mut chain)) = controller.peer_lineage(parent) {
                    let next_hops = hops.saturating_add(1);
                    if chain.last().copied() != Some(parent) {
                        chain.push(parent);
                    }
                    chain.push(id);
                    (Some(next_hops), chain)
                } else {
                    (None, Vec::new())
                };
            if !controller
                .send_subagent_from(parent, id, text, peer_hops, chain)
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
                        Ok(stopped) => stopped_count += usize::from(stopped),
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
                let stopped = controller
                    .stop_subagent(id, parent)
                    .map_err(ApiError::store)?;
                Ok(json!({
                    "thread": id.get(),
                    "status": stop_status(stopped, before),
                    "stopped": usize::from(stopped),
                    "results": [{
                        "thread": id.get(),
                        "title": title,
                        "status_before": status_before,
                        "status_after": controller.thread_state(id)
                    }]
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
    use crate::store::Store;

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
