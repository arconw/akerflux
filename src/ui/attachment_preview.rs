use super::{AppWindow, Shared, ViewState, screenshots};
use crate::app::Controller;
use crate::domain::{Attachment, AttachmentContent, MessageId};
use slint::{ComponentHandle, Image};
use std::path::Path;

const MAX_TEXT_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn bind(ui: &AppWindow, controller: &Shared<Controller>, view: &Shared<ViewState>) {
    let (weak, controller, view) = (ui.as_weak(), controller.clone(), view.clone());
    let thumbnail_controller = controller.clone();
    ui.on_marker_preview(move |message_id, marker| {
        let Some(ui) = weak.upgrade() else { return };
        open(
            &ui,
            &controller.borrow(),
            &view.borrow(),
            message_id.as_str(),
            marker.as_str(),
        );
    });
    let weak = ui.as_weak();
    ui.on_thumbnail_preview(move |message_id, index| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(attachment) =
            thumbnail_attachment(&thumbnail_controller.borrow(), message_id.as_str(), index)
        else {
            return;
        };
        show(&ui, &attachment);
    });
    let weak = ui.as_weak();
    ui.on_attachment_preview_close(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_attachment_preview_open(false);
        }
    });
}

fn open(ui: &AppWindow, controller: &Controller, view: &ViewState, message_id: &str, marker: &str) {
    let attachment = if message_id.is_empty() {
        view.current
            .and_then(|id| view.drafts.get(&id))
            .and_then(|draft| {
                draft
                    .payload()
                    .into_iter()
                    .find(|item| item.marker == marker)
            })
    } else {
        message_attachment(controller, message_id, marker)
    };
    let Some(attachment) = attachment else {
        return;
    };
    show(ui, &attachment);
}

fn show(ui: &AppWindow, attachment: &Attachment) {
    match &attachment.content {
        AttachmentContent::Image(image) => {
            ui.set_attachment_preview_kind("image".into());
            ui.set_attachment_preview_title("Image attachment".into());
            ui.set_attachment_preview_detail(if attachment.marker.is_empty() {
                "Screenshot".into()
            } else {
                attachment.marker.clone().into()
            });
            ui.set_attachment_preview_text("".into());
            ui.set_attachment_preview_image(screenshots::display(image).unwrap_or_default());
        }
        AttachmentContent::Text(text) => {
            ui.set_attachment_preview_kind("text".into());
            ui.set_attachment_preview_title(attachment.marker.clone().into());
            ui.set_attachment_preview_detail("Text attachment".into());
            ui.set_attachment_preview_text(text.to_string().into());
            ui.set_attachment_preview_image(Image::default());
        }
        AttachmentContent::File(path) => {
            let name = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            ui.set_attachment_preview_kind("file".into());
            ui.set_attachment_preview_title(name.into());
            ui.set_attachment_preview_detail(path.display().to_string().into());
            ui.set_attachment_preview_text(read_text_file(path).unwrap_or_default().into());
            ui.set_attachment_preview_image(Image::default());
        }
    }
    ui.set_attachment_preview_open(true);
}

fn message(controller: &Controller, message_id: &str) -> Option<crate::domain::Message> {
    let id = message_id.strip_prefix("message-")?.parse::<u64>().ok()?;
    let id = MessageId::new(id);
    let selected = controller
        .selection()
        .and_then(|thread| controller.thread(thread));
    selected
        .into_iter()
        .chain(controller.threads().iter())
        .find_map(|thread| {
            thread
                .messages
                .iter()
                .find(|message| message.id == id)
                .cloned()
        })
}

fn message_attachment(
    controller: &Controller,
    message_id: &str,
    marker: &str,
) -> Option<Attachment> {
    message(controller, message_id)?
        .attachments
        .into_iter()
        .find(|item| item.marker == marker)
}

/// Images render as thumbnails in `Message::images` order: image attachments
/// first, then raw screenshots. Raw screenshots have no marker, so they are
/// previewed from the image itself.
fn thumbnail_attachment(
    controller: &Controller,
    message_id: &str,
    index: i32,
) -> Option<Attachment> {
    let index = usize::try_from(index).ok()?;
    let message = message(controller, message_id)?;
    let image_count = message
        .attachments
        .iter()
        .filter(|item| item.image().is_some())
        .count();
    if index < image_count {
        return message
            .attachments
            .into_iter()
            .filter(|item| item.image().is_some())
            .nth(index);
    }
    let screenshot = message.screenshots.get(index - image_count)?;
    Some(Attachment {
        marker: String::new(),
        content: AttachmentContent::Image(screenshot.clone()),
    })
}

fn read_text_file(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_TEXT_PREVIEW_BYTES {
        return None;
    }
    let extension = path.extension()?.to_str()?;
    if !extension.eq_ignore_ascii_case("txt") {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentId;
    use crate::app::LaunchProvider;
    use crate::domain::{Message, MessageKind};
    use crate::ui::AppBridge;
    use slint::VecModel;
    use std::{cell::RefCell, rc::Rc, sync::Arc};

    #[test]
    fn marker_preview_callback_opens_a_text_attachment() {
        let _ = i_slint_core::platform::set_platform(Box::new(
            i_slint_backend_testing::TestingBackend::new(
                i_slint_backend_testing::TestingBackendOptions {
                    mock_time: true,
                    threading: false,
                    renderer_name: Some("software".into()),
                },
            ),
        ));
        let launch: LaunchProvider = Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
        let mut controller = Controller::load(None, launch);
        let thread = controller.create_thread(AgentId::OpenCode, ".");
        let marker = "[Lorem ipsum…]";
        let mut message = Message::new(
            MessageId::new(1),
            None,
            MessageKind::User,
            format!("see {marker}"),
        );
        message.attachments.push(Attachment {
            marker: marker.into(),
            content: AttachmentContent::Text("full body".into()),
        });
        controller.test_seed_transcript(thread, vec![message]);
        controller.select(thread);

        let ui = AppWindow::new().expect("window");
        let _bridge = AppBridge::attach(
            &ui,
            Rc::new(RefCell::new(controller)),
            Rc::new(VecModel::default()),
        );
        ui.invoke_marker_preview("message-1".into(), marker.into());
        assert!(ui.get_attachment_preview_open());
        assert_eq!(ui.get_attachment_preview_kind(), "text");
        assert_eq!(ui.get_attachment_preview_text(), "full body");
        assert_eq!(ui.get_attachment_preview_title(), marker);

        ui.invoke_attachment_preview_close();
        assert!(!ui.get_attachment_preview_open());
    }

    #[test]
    fn thumbnail_preview_opens_the_image_at_that_index() {
        let _ = i_slint_core::platform::set_platform(Box::new(
            i_slint_backend_testing::TestingBackend::new(
                i_slint_backend_testing::TestingBackendOptions {
                    mock_time: true,
                    threading: false,
                    renderer_name: Some("software".into()),
                },
            ),
        ));
        let launch: LaunchProvider = Arc::new(|_| Err(crate::agents::LaunchError::Disabled));
        let mut controller = Controller::load(None, launch);
        let thread = controller.create_thread(AgentId::OpenCode, ".");
        let first = "[image 1]";
        let second = "[image 2]";
        let mut message = Message::new(
            MessageId::new(1),
            None,
            MessageKind::User,
            format!("first {first} then {second}"),
        );
        let png = |color: [u8; 4]| {
            let image = image::RgbaImage::from_pixel(2, 1, image::Rgba(color));
            let mut bytes = Vec::new();
            image
                .write_to(
                    &mut std::io::Cursor::new(&mut bytes),
                    image::ImageFormat::Png,
                )
                .unwrap();
            crate::domain::Screenshot::from_png(&bytes)
        };
        message.attachments.push(Attachment {
            marker: first.into(),
            content: AttachmentContent::Image(png([255, 0, 0, 255])),
        });
        message.attachments.push(Attachment {
            marker: "[text 1]".into(),
            content: AttachmentContent::Text("body".into()),
        });
        message.attachments.push(Attachment {
            marker: second.into(),
            content: AttachmentContent::Image(png([0, 0, 255, 255])),
        });
        message.screenshots.push(png([0, 255, 0, 255]));
        controller.test_seed_transcript(thread, vec![message]);
        controller.select(thread);

        let ui = AppWindow::new().expect("window");
        let _bridge = AppBridge::attach(
            &ui,
            Rc::new(RefCell::new(controller)),
            Rc::new(VecModel::default()),
        );
        ui.invoke_thumbnail_preview("message-1".into(), 1);
        assert!(ui.get_attachment_preview_open());
        assert_eq!(ui.get_attachment_preview_kind(), "image");
        assert_eq!(ui.get_attachment_preview_detail(), second);
        assert_eq!(ui.get_attachment_preview_image().size().width, 2);
        assert_eq!(ui.get_attachment_preview_image().size().height, 1);

        ui.invoke_attachment_preview_close();
        ui.invoke_thumbnail_preview("message-1".into(), 2);
        assert!(ui.get_attachment_preview_open());
        assert_eq!(ui.get_attachment_preview_kind(), "image");
        assert_eq!(ui.get_attachment_preview_detail(), "Screenshot");

        ui.invoke_attachment_preview_close();
        ui.invoke_thumbnail_preview("message-1".into(), 3);
        assert!(!ui.get_attachment_preview_open());
    }
}
