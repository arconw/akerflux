use super::*;
use crate::agents::AgentId;
use crate::app::{ImportSession, ImportState};
use std::sync::Arc;

fn ensure_testing_backend() {
    let _ = i_slint_core::platform::set_platform(Box::new(
        i_slint_backend_testing::TestingBackend::new(
            i_slint_backend_testing::TestingBackendOptions {
                mock_time: true,
                threading: false,
                renderer_name: Some("software".into()),
            },
        ),
    ));
}

fn scratch(prefix: &str) -> tempfile::TempDir {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".tmp");
    std::fs::create_dir_all(&root).expect("scratch root");
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(root)
        .expect("scratch directory")
}

fn row(id: &str, workspace: &std::path::Path) -> ImportSession {
    ImportSession {
        agent: AgentId::OpenCode,
        session_id: id.into(),
        workspace: workspace.to_path_buf(),
        title: Some(format!("Session {id}")),
        updated_at: None,
    }
}

#[test]
fn import_row_callbacks_show_selection_imported_and_errors() {
    ensure_testing_backend();
    let dir = scratch("ui-import-batch-");
    let workspace = dir.path().join("ws");
    let missing = dir.path().join("missing");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut controller = Controller::load(
        None,
        Arc::new(|_| Err(crate::agents::LaunchError::MissingCommand)),
    );
    controller.set_import_state_for_test(ImportState {
        agent: Some(AgentId::OpenCode),
        listing_id: Some("listing".into()),
        sessions: vec![row("one", &workspace), row("two", &missing)],
        ..ImportState::default()
    });
    let controller = Rc::new(RefCell::new(controller));
    let ui = AppWindow::new().unwrap();
    let bridge = AppBridge::attach(&ui, controller.clone(), Rc::new(VecModel::default()));
    bridge.refresh(&ui);

    let rows = ui.get_import_sessions();
    assert_eq!(rows.row_count(), 2);
    assert_eq!(ui.get_import_eligible_count(), 2);
    assert_eq!(ui.get_import_selected_count(), 0);

    ui.invoke_import_toggle(0);
    let rows = ui.get_import_sessions();
    assert!(rows.row_data(0).unwrap().selected);
    assert_eq!(ui.get_import_selected_count(), 1);

    ui.invoke_import_toggle_all();
    assert_eq!(ui.get_import_selected_count(), 2);
    ui.invoke_import_toggle_all();
    assert_eq!(ui.get_import_selected_count(), 0);

    ui.invoke_import_toggle_all();
    ui.invoke_import_selected();
    let rows = ui.get_import_sessions();
    let first = rows.row_data(0).unwrap();
    assert!(first.opening && !first.selected && !first.imported);
    let second = rows.row_data(1).unwrap();
    assert!(second.selected && !second.imported);
    assert!(second.error.contains("Workspace folder not found"));
    assert_eq!(ui.get_import_selected_count(), 1);

    ui.invoke_import_toggle(0);
    assert_eq!(
        ui.get_import_selected_count(),
        1,
        "a row opening its session is not selectable"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        controller.borrow_mut().poll();
        bridge.refresh(&ui);
        let first = ui.get_import_sessions().row_data(0).unwrap();
        if !first.opening {
            assert!(first.selected && !first.imported && !first.error.is_empty());
            break;
        }
        assert!(std::time::Instant::now() < deadline, "import never settled");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    controller.borrow_mut().shutdown();
}
