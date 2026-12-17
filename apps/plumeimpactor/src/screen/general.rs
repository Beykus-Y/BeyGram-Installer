use iced::widget::{button, column, container, image, row, text};
use iced::{Center, Color, Element, Fill, Task};
use idevice::usbmuxd::Connection;
use plume_utils::{Device, Package};
use rust_i18n::t;

use crate::appearance;
use std::sync::OnceLock;

const INSTALL_IMAGE: &[u8] = include_bytes!("./general.png");
const INSTALL_IMAGE_HEIGHT: f32 = 84.0;
const GITHUB_URL: &str = "https://github.com/claration/Impactor";
const DONATE_URL: &str = "https://github.com/sponsors/claration";

#[derive(Debug, Clone)]
pub enum Message {
    FilesHovered,
    FilesHoveredLeft,
    FilesDropped(Vec<std::path::PathBuf>),
    OpenFileDialog,
    FileSelected(Option<std::path::PathBuf>),
    NavigateToInstaller(plume_utils::Package),
    NavigateToUtilities,
    OpenGitHub,
    OpenDonate,
}

#[derive(Debug, Clone, Default)]
pub struct GeneralScreen;

impl GeneralScreen {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenFileDialog => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .add_filter(t!("ipa"), &["ipa", "tipa"])
                            .set_title(t!("select_ipa"))
                            .pick_file()
                            .await
                            .map(|file| file.path().to_path_buf())
                    },
                    Message::FileSelected,
                );
            }
            Message::FileSelected(path) => {
                if let Some(path) = path {
                    if let Ok(package) = Package::new(path) {
                        return Task::done(Message::NavigateToInstaller(package));
                    }
                }
                Task::none()
            }
            Message::FilesDropped(paths) => {
                for path in paths {
                    if let Some(ext) = path.extension() {
                        if ext == "ipa" || ext == "tipa" {
                            if let Ok(package) = Package::new(path) {
                                return Task::done(Message::NavigateToInstaller(package));
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::OpenGitHub => {
                let _ = open::that(GITHUB_URL);
                Task::none()
            }
            Message::OpenDonate => {
                let _ = open::that(DONATE_URL);
                Task::none()
            }
            _ => Task::none(),
        }
    }

    pub fn view(&self, target: Option<&Device>) -> Element<'_, Message> {
        static INSTALL_IMAGE_HANDLE: OnceLock<image::Handle> = OnceLock::new();
        let image_handle =
            INSTALL_IMAGE_HANDLE.get_or_init(|| image::Handle::from_bytes(INSTALL_IMAGE));

        let screen_content = column![
            image(image_handle.clone()).height(INSTALL_IMAGE_HEIGHT),
            text(crate::DISPLAY_NAME).size(28),
            text(t!("drag_and_drop")).size(16),
            text(if target.is_some() {
                t!("welcome_review_package")
            } else {
                t!("welcome_without_device")
            })
            .align_x(Center),
            usb_onboarding(target)
        ]
        .spacing(10)
        .align_x(Center);

        let footer_links = row![
            button(appearance::icon_text(
                appearance::STAR,
                t!("welcome_upstream_source"),
                Some(Color::from_rgb(1.0, 0.75, 0.8)),
            ))
            .on_press(Message::OpenGitHub)
            .style(iced::widget::button::text),
            button(appearance::icon_text(
                appearance::STAR,
                t!("welcome_upstream_support"),
                Some(Color::from_rgb(1.0, 0.75, 0.8)),
            ))
            .on_press(Message::OpenDonate)
            .style(iced::widget::button::text)
        ];

        column![
            container(screen_content).center(Fill).height(Fill),
            container(footer_links).width(Fill),
            self.view_buttons()
        ]
        .into()
    }

    fn view_buttons(&self) -> Element<'_, Message> {
        container(
            row![
                button(appearance::icon_text(
                    appearance::WRENCH,
                    t!("utilities"),
                    None
                ))
                .on_press(Message::NavigateToUtilities)
                .width(Fill)
                .style(appearance::s_button),
                button(appearance::icon_text(
                    appearance::DOWNLOAD,
                    t!("import_ipa"),
                    None
                ))
                .on_press(Message::OpenFileDialog)
                .width(Fill)
                .style(appearance::s_button)
            ]
            .spacing(appearance::THEME_PADDING),
        )
        .width(Fill)
        .into()
    }
}

fn selected_target_uses_usb(target: Option<&Device>) -> bool {
    target
        .filter(|target| !target.is_mac)
        .and_then(|target| target.usbmuxd_device.as_ref())
        .is_some_and(|device| device.connection_type == Connection::Usb)
}

fn usb_onboarding(target: Option<&Device>) -> Element<'static, Message> {
    let (heading, instructions) = if selected_target_uses_usb(target) {
        (t!("welcome_usb_selected"), t!("welcome_usb_selected_help"))
    } else {
        (
            t!("welcome_usb_not_selected"),
            t!("welcome_usb_not_selected_help"),
        )
    };

    container(
        column![text(heading).size(14), text(instructions)]
            .spacing(5)
            .width(Fill),
    )
    .width(Fill)
    .max_width(410)
    .padding(12)
    .style(container::rounded_box)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::usbmuxd::UsbmuxdDevice;

    fn target(transport: Option<Connection>, is_mac: bool) -> Device {
        Device {
            name: "Synthetic test target".into(),
            udid: "synthetic".into(),
            device_id: 1,
            usbmuxd_device: transport.map(|connection_type| UsbmuxdDevice {
                connection_type,
                udid: "synthetic".into(),
                device_id: 1,
            }),
            is_mac,
        }
    }

    #[test]
    fn only_a_selected_usb_transport_gets_the_usb_status() {
        let usb = target(Some(Connection::Usb), false);
        assert!(selected_target_uses_usb(Some(&usb)));
        assert!(!selected_target_uses_usb(None));
    }

    #[test]
    fn non_usb_and_missing_transport_still_show_connection_instructions() {
        for target in [
            target(
                Some(Connection::Network(std::net::Ipv4Addr::LOCALHOST.into())),
                false,
            ),
            target(Some(Connection::Unknown("unreported".into())), false),
            target(None, false),
            target(None, true),
        ] {
            assert!(!selected_target_uses_usb(Some(&target)));
        }
    }
}
