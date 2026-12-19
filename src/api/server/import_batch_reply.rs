use super::*;
use crate::app::ImportConnection;

pub(super) struct ImportBatchReply {
    id: Value,
    caller: Caller,
    listing: String,
    result: Value,
    opening: Vec<(usize, ImportConnection)>,
}

impl ApiServer {
    pub(super) fn start_import_batch_reply(
        &mut self,
        index: usize,
        id: Value,
        caller: Caller,
        listing: String,
        result: Value,
        controller: &mut Controller,
    ) {
        let opening = result["results"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(row, result)| {
                let thread = ThreadId::new(result["thread"]["id"].as_u64()?);
                Some((row, controller.import_connection(thread)?))
            })
            .collect();
        self.peers[index].import_batch = Some(ImportBatchReply {
            id,
            caller,
            listing,
            result,
            opening,
        });
        self.finish_import_batch(index, controller);
    }

    pub(super) fn finish_import_batch(&mut self, index: usize, controller: &mut Controller) {
        let Some(mut pending) = self.peers[index].import_batch.take() else {
            return;
        };
        if self.peers[index].closed {
            return;
        }
        if let Err(error) = self.authorize(&pending.caller, "sessions.import") {
            self.peers[index].queue_error(pending.id, &error);
            return;
        }
        pending.opening.retain(|(row, connection)| {
            match controller.import_connection_result(*connection) {
                None => true,
                Some(Ok(())) => false,
                Some(Err(error)) => {
                    let result = &mut pending.result["results"][*row];
                    *result = json!({ "index": result["index"], "ok": false, "error": error });
                    false
                }
            }
        });
        if !pending.opening.is_empty() {
            self.peers[index].import_batch = Some(pending);
            return;
        }
        if let Some(results) = pending.result["results"].as_array() {
            let imported = results.iter().filter(|row| row["ok"] == true).count();
            let failed = results.len() - imported;
            pending.result["imported"] = json!(imported);
            pending.result["failed"] = json!(failed);
            if failed == 0
                && let Some(owner) = import_owner(&pending.caller)
            {
                controller.close_completed_import(&owner, &pending.listing);
            }
        }
        controller.plugin_action_post("sessions.import", &pending.result);
        self.peers[index].queue_result(pending.id, pending.result);
    }
}
