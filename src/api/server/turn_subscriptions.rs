use super::*;

const MAX_TURNS_PER_UPDATE: usize = 32;

pub(super) struct TurnSubscription {
    grant: String,
    last_seen: u64,
}

fn is_peer(subscriber: &Thread, watched: &Thread) -> bool {
    subscriber.id != watched.id && subscriber.subagent.is_some() == watched.subagent.is_some()
}

impl ApiServer {
    pub(super) fn change_turn_subscription(
        &mut self,
        caller: &Caller,
        operation: &str,
        params: &Params,
        controller: &mut Controller,
    ) -> Result<Value, ApiError> {
        let Caller::Parent {
            thread: subscriber,
            grant,
        } = caller
        else {
            return Err(ApiError::invalid_state(
                "A peer subscription requires a caller bound to a chat.",
            ));
        };
        let watched = thread_id(params)?;
        let pair = (*subscriber, watched);
        if operation == "threads.unsubscribe" {
            self.turn_subscriptions.remove(&pair);
            return Ok(json!({ "subscribed": false }));
        }
        if subscriber == &watched {
            return Err(ApiError::invalid_params(
                "A chat cannot subscribe to itself.",
            ));
        }
        self.require_chat_target_authority(caller, watched, operation, controller)?;
        let source = expect_thread(controller, watched)?;
        if !is_peer(expect_thread(controller, *subscriber)?, source) {
            return Err(ApiError::invalid_state(
                "Turn subscriptions require chats of the same rank.",
            ));
        }
        let last = source
            .completed_turns
            .last()
            .map_or(0, |turn| turn.id.get());
        let subscription =
            self.turn_subscriptions
                .entry(pair)
                .or_insert_with(|| TurnSubscription {
                    grant: grant.clone(),
                    last_seen: last,
                });
        if subscription.grant != *grant {
            subscription.grant.clone_from(grant);
            subscription.last_seen = last;
        }
        Ok(json!({ "subscribed": true }))
    }

    pub(super) fn deliver_turn_subscriptions(&mut self, controller: &mut Controller) -> bool {
        if self.shutdown || self.turn_subscriptions.is_empty() {
            return false;
        }
        let mut subscriptions = std::mem::take(&mut self.turn_subscriptions);
        let mut updates = BTreeMap::<ThreadId, Vec<String>>::new();
        subscriptions.retain(|(subscriber, watched), subscription| {
            let (Some(recipient), Some(source)) =
                (controller.thread(*subscriber), controller.thread(*watched))
            else {
                return false;
            };
            let caller = Caller::Parent {
                thread: *subscriber,
                grant: subscription.grant.clone(),
            };
            if !is_peer(recipient, source)
                || !self.turn_subscription_allowed(&caller, *watched, controller)
            {
                return false;
            }
            if !controller.can_deliver_peer_update(*subscriber) {
                return true;
            }

            let lines = updates.entry(*subscriber).or_default();
            let ready = source
                .completed_turns
                .partition_point(|turn| turn.id.get() <= subscription.last_seen);
            for turn in &source.completed_turns[ready..] {
                if lines.len() == MAX_TURNS_PER_UPDATE {
                    break;
                }
                subscription.last_seen = turn.id.get();
                // A notification turn must never wake a peer's notification turn.
                if source
                    .messages
                    .iter()
                    .find(|msg| msg.id == turn.prompt)
                    .is_some_and(|msg| msg.host)
                {
                    continue;
                }
                if turn.outcome == crate::domain::TurnOutcome::Completed
                    && !source.has_result(turn.id)
                {
                    continue;
                }
                let title = source
                    .title
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let title = title.chars().take(80).collect::<String>();
                let outcome = match turn.outcome {
                    crate::domain::TurnOutcome::Completed => "completed",
                    crate::domain::TurnOutcome::Cancelled => "cancelled",
                    crate::domain::TurnOutcome::Failed => "failed",
                    crate::domain::TurnOutcome::Interrupted => "interrupted",
                };
                lines.push(format!(
                    "- #{watched} \"{title}\": turn {} {outcome}",
                    turn.id
                ));
            }
            true
        });
        self.turn_subscriptions = subscriptions;

        let mut changed = false;
        for (subscriber, lines) in updates {
            if !lines.is_empty() {
                let text = format!("[Akerflux] Peer update:\n{}", lines.join("\n"));
                controller.deliver_peer_update(subscriber, text);
                changed = true;
            }
        }
        changed
    }

    fn turn_subscription_allowed(
        &self,
        caller: &Caller,
        watched: ThreadId,
        controller: &Controller,
    ) -> bool {
        const CAPABILITY: &str = "threads.subscribe";
        if self.authorize(caller, CAPABILITY, controller).is_err() {
            return false;
        }
        self.approval_attempt(
            caller,
            CAPABILITY.to_owned(),
            watched.get().to_string(),
            "thread".to_owned(),
            String::new(),
        )
        .is_ok_and(|attempt| {
            self.approvals.ensure_settled(&attempt).is_ok()
                && self
                    .chat_authority_covered(
                        &attempt,
                        CAPABILITY,
                        self.caller_can_see_thread(caller, controller, watched),
                        controller,
                    )
                    .unwrap_or(false)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finish_with_reply(controller: &mut Controller, thread: ThreadId) {
        let turn = controller.thread(thread).unwrap().active_ticket().unwrap().turn;
        let reply = crate::domain::Message::new(
            crate::domain::MessageId::new(10_000 + turn.get()),
            Some(turn),
            crate::domain::MessageKind::Agent,
            "Done".to_owned(),
        );
        controller.test_insert_transcript(thread, usize::MAX, vec![reply]);
        controller.test_finish_running(thread);
    }

    #[test]
    fn peer_completions_are_coalesced_and_unsubscribe_or_delete_stops_delivery() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(".tmp");
        let directory = tempfile::tempdir_in(root).unwrap();
        let parent = directory.path().join("work");
        let child = parent.join("component");
        std::fs::create_dir_all(&child).unwrap();
        let mut server = ApiServer::start(&Profile::new(directory.path().join("profile"))).unwrap();
        let mut controller = Controller::load(
            None,
            std::sync::Arc::new(|_| Err(agents::LaunchError::MissingCommand)),
        );
        server.apply_launch_environment(&mut controller);
        let subscriber = controller.create_thread(AgentId::OpenCode, &parent);
        let source = controller.create_thread(AgentId::OpenCode, &child);
        let token = server
            .parent_grants
            .token(subscriber, AgentId::OpenCode, None)
            .unwrap();
        let (_, grant) = server.parent_grants.authenticate(&token).unwrap();
        let caller = Caller::Parent {
            thread: subscriber,
            grant: grant.id,
        };
        let subscription = json!({ "thread": source.get() });
        server
            .dispatch(
                &caller,
                "threads.subscribe",
                subscription.clone(),
                &mut controller,
            )
            .unwrap();

        controller.test_mark_running(source);
        controller.test_finish_running(source);
        assert!(
            !server.poll(&mut controller),
            "a turn without a reply is not reported"
        );

        controller.stop(subscriber);
        controller.test_mark_running(source);
        finish_with_reply(&mut controller, source);
        assert!(
            !server.poll(&mut controller),
            "stopped subscriber is not woken"
        );

        controller.test_mark_running(subscriber);
        controller.test_mark_running(source);
        finish_with_reply(&mut controller, source);
        assert!(!server.poll(&mut controller), "busy subscriber waits");
        controller.test_finish_running(subscriber);
        assert!(server.poll(&mut controller));
        let subscriber_updates = || {
            controller
                .thread(subscriber)
                .unwrap()
                .messages
                .iter()
                .filter(|message| {
                    message.host && message.text.starts_with("[Akerflux] Peer update:")
                })
                .map(|message| message.text.clone())
                .collect::<Vec<_>>()
        };
        let messages = subscriber_updates();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].matches("completed").count(), 2);
        assert!(
            !server.poll(&mut controller),
            "poll does not repeat delivery"
        );

        server
            .dispatch(
                &caller,
                "threads.unsubscribe",
                subscription.clone(),
                &mut controller,
            )
            .unwrap();
        controller.test_mark_running(source);
        finish_with_reply(&mut controller, source);
        assert!(!server.poll(&mut controller));
        server
            .dispatch(&caller, "threads.subscribe", subscription, &mut controller)
            .unwrap();
        assert!(controller.delete(source));
        assert!(!server.poll(&mut controller));
        assert!(server.turn_subscriptions.is_empty());
        controller.shutdown();
    }
}
