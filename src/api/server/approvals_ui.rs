//! Typed desktop owner facade for the shared approval surface. Every call
//! still goes through the authenticated dispatcher and its validation.

use super::*;
use crate::api::approvals::{ApprovalAuditEvent, ApprovalGrant, ApprovalRequest};
use crate::app::Controller;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

impl ApiServer {
    fn desktop_owner_call(
        &mut self,
        method: &str,
        params: Value,
        controller: &mut Controller,
    ) -> Result<Value, ApiError> {
        let caller = Caller::Owner {
            client: "desktop".into(),
        };
        self.dispatch(&caller, method, params, controller)
    }

    pub(crate) fn desktop_permissions_pending(
        &mut self,
        controller: &mut Controller,
    ) -> Result<Vec<ApprovalRequest>, ApiError> {
        let value = self.desktop_owner_call("permissions.pending", json!({}), controller)?;
        list_field(&value, "requests")
    }

    pub(crate) fn desktop_approval_grants(
        &mut self,
        controller: &mut Controller,
    ) -> Result<Vec<ApprovalGrant>, ApiError> {
        let value =
            self.desktop_owner_call("grant.list", json!({ "approvals": true }), controller)?;
        list_field(&value, "grants")
    }

    pub(crate) fn desktop_approval_audit(
        &mut self,
        controller: &mut Controller,
    ) -> Result<Vec<ApprovalAuditEvent>, ApiError> {
        let value = self.desktop_owner_call("permissions.audit", json!({}), controller)?;
        list_field(&value, "events")
    }

    pub(crate) fn desktop_approval_decide(
        &mut self,
        request_id: &str,
        scope: &str,
        approve: bool,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        let method = if approve {
            "permissions.approve"
        } else {
            "permissions.deny"
        };
        self.desktop_owner_call(
            method,
            json!({ "request_id": request_id, "scope": scope }),
            controller,
        )
        .map(|_| ())
    }

    pub(crate) fn desktop_approval_revoke(
        &mut self,
        grant_id: &str,
        controller: &mut Controller,
    ) -> Result<(), ApiError> {
        self.desktop_owner_call("grant.revoke", json!({ "grant": grant_id }), controller)
            .map(|_| ())
    }
}

fn list_field<T: DeserializeOwned>(value: &Value, field: &str) -> Result<Vec<T>, ApiError> {
    let items = value
        .get(field)
        .cloned()
        .ok_or_else(|| ApiError::internal(format!("approval response is missing {field}")))?;
    serde_json::from_value(items).map_err(|error| {
        ApiError::internal(format!("invalid {field} in approval response: {error}"))
    })
}
