//! Controller entry points for the extension host.

use super::*;

impl Controller {
    #[must_use]
    pub fn extensions(&self) -> Option<&ExtensionHost> {
        self.extensions.as_ref()
    }

    fn plugin_host(&self) -> Result<&ExtensionHost, String> {
        self.extensions
            .as_ref()
            .ok_or_else(|| "plugin support is unavailable for this profile".to_owned())
    }

    fn plugin_host_mut(&mut self) -> Result<&mut ExtensionHost, String> {
        self.extensions
            .as_mut()
            .ok_or_else(|| "plugin support is unavailable for this profile".to_owned())
    }

    pub fn plugin_list(&self) -> Result<Vec<PluginSummary>, String> {
        Ok(self.plugin_host()?.list())
    }

    #[must_use]
    pub fn plugin_startup_error(&self) -> Option<&str> {
        self.extensions
            .as_ref()
            .and_then(ExtensionHost::startup_error)
    }

    pub fn plugin_inspect_installed(&self, id: &str) -> Result<PluginSummary, String> {
        self.plugin_host()?
            .summary(id)
            .ok_or_else(|| format!("plugin {id} is not installed"))
    }

    pub fn plugin_inspect_source(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PackageInspection, String> {
        let result = self.plugin_host_mut()?.inspect_source(source, digest);
        self.touch();
        result
    }

    pub fn plugin_install(
        &mut self,
        source: &Path,
        digest: Option<&str>,
    ) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.install(source, digest);
        self.touch();
        result
    }

    pub fn plugin_configure(
        &mut self,
        id: &str,
        settings: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.configure(id, settings);
        self.touch();
        result
    }

    pub fn plugin_enable(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.enable(id);
        self.touch();
        result
    }

    pub fn plugin_disable(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.disable(id);
        self.touch();
        result
    }

    pub fn plugin_update(
        &mut self,
        id: &str,
        source: &Path,
        digest: Option<&str>,
        accept_capabilities: bool,
    ) -> Result<PluginSummary, String> {
        let result = self
            .plugin_host_mut()?
            .update(id, source, digest, accept_capabilities);
        self.touch();
        result
    }

    pub fn plugin_uninstall(&mut self, id: &str) -> Result<PluginSummary, String> {
        let result = self.plugin_host_mut()?.uninstall(id);
        self.touch();
        result
    }

    pub fn plugin_invoke(
        &mut self,
        id: &str,
        kind: ContributionKind,
        contribution: &str,
        input: serde_json::Value,
        timeout_ms: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let result = self
            .plugin_host_mut()?
            .invoke(id, kind, contribution, input, timeout_ms);
        self.touch();
        result
    }

    pub fn plugin_health(&mut self, id: &str) -> Result<serde_json::Value, String> {
        let result = self.plugin_host_mut()?.health(id);
        self.touch();
        result
    }

    pub fn plugin_views(&self) -> Result<Vec<SurfaceSummary>, String> {
        Ok(self.plugin_host()?.surfaces())
    }

    /// Opens a live contributed view. URL surfaces open in the external
    /// browser; panel surfaces return the owner-bound custom content.
    pub fn plugin_open_view(&mut self, view_id: &str) -> Result<PluginView, String> {
        let view = self.plugin_host_mut()?.open_view(view_id);
        if let Ok(view) = &view
            && view.kind == "url"
            && let Some(url) = &view.url
        {
            crate::browser::open_external_url(url)?;
        }
        self.touch();
        view
    }

    pub fn plugin_view_message(
        &mut self,
        view_id: &str,
        message: serde_json::Value,
    ) -> Result<PluginView, String> {
        let result = self.plugin_host_mut()?.send_view_message(view_id, message);
        self.touch();
        result
    }

    /// Re-evaluates supervised runtimes so a lifecycle change or a revoked
    /// grant becomes visible without restarting the desktop.
    pub fn plugin_refresh(&mut self) -> bool {
        self.poll()
    }

    pub fn plugin_pre_action(&mut self, action: &str, input: serde_json::Value) -> HookOutcome {
        let Some(host) = &mut self.extensions else {
            return HookOutcome::Continue;
        };
        let outcome = host.run_pre_action(action, input);
        self.touch();
        outcome
    }

    pub fn plugin_action_post(&mut self, action: &str, result: &serde_json::Value) {
        if let Some(host) = &mut self.extensions {
            host.emit_action_post(action, result);
        }
    }
}
