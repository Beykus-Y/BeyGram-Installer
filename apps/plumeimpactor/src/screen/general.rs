use iced::widget::{button, column, container, image, row, text};
use iced::{Center, Color, Element, Fill, Task};
use idevice::usbmuxd::Connection;
use plume_utils::{Device, Package};
use rust_i18n::t;

use crate::appearance;
use std::{path::PathBuf, sync::OnceLock};

const INSTALL_IMAGE: &[u8] = include_bytes!("./general.png");
const INSTALL_IMAGE_HEIGHT: f32 = 84.0;
const GITHUB_URL: &str = "https://github.com/claration/Impactor";
const DONATE_URL: &str = "https://github.com/sponsors/claration";

#[derive(Debug, Clone)]
pub enum Message {
    FilesHovered,
    FilesHoveredLeft,
    FilesDropped(Vec<PathBuf>),
    OpenFileDialog,
    FileSelected(Option<PathBuf>),
    NavigateToInstaller(plume_utils::Package),
    NavigateToUtilities,
    OpenGitHub,
    OpenDonate,
    #[cfg(windows)]
    CheckWireless,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImportFailure {
    UnsupportedExtension,
    UnreadablePackage,
}

#[derive(Debug, Clone, Default)]
pub struct GeneralScreen {
    import_failure: Option<ImportFailure>,
}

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
            Message::FileSelected(path) => self.try_import(path),
            Message::FilesDropped(paths) => self.try_import(paths),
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

    fn try_import(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Task<Message> {
        match import_first(paths, |path| Package::new(path).ok()) {
            Ok(Some(package)) => {
                self.import_failure = None;
                Task::done(Message::NavigateToInstaller(package))
            }
            Ok(None) => Task::none(),
            Err(failure) => {
                self.import_failure = Some(failure);
                Task::none()
            }
        }
    }

    pub fn view(
        &self,
        target: Option<&Device>,
        #[cfg(windows)] recovery: &crate::windows_discovery::Recovery,
        #[cfg(windows)] available: &[Device],
    ) -> Element<'_, Message> {
        static INSTALL_IMAGE_HANDLE: OnceLock<image::Handle> = OnceLock::new();
        let image_handle =
            INSTALL_IMAGE_HANDLE.get_or_init(|| image::Handle::from_bytes(INSTALL_IMAGE));

        let screen_content = column![
            image(image_handle.clone()).height(INSTALL_IMAGE_HEIGHT),
            text(crate::DISPLAY_NAME).size(28),
            text(t!("drag_and_drop")).size(16),
            container(
                text(match self.import_failure {
                    Some(ImportFailure::UnsupportedExtension) => {
                        t!("welcome_import_unsupported")
                    }
                    Some(ImportFailure::UnreadablePackage) => t!("welcome_import_unreadable"),
                    None if target.is_some() => t!("welcome_review_package"),
                    None => t!("welcome_without_device"),
                })
                .width(Fill)
                .align_x(Center),
            )
            .max_width(410),
            onboarding(
                target,
                #[cfg(windows)]
                recovery,
                #[cfg(windows)]
                available,
            )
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

fn import_first<T>(
    paths: impl IntoIterator<Item = PathBuf>,
    mut open: impl FnMut(PathBuf) -> Option<T>,
) -> Result<Option<T>, ImportFailure> {
    let mut failure = None;
    for path in paths {
        let supported = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("ipa") || extension.eq_ignore_ascii_case("tipa")
            });
        if !supported {
            failure.get_or_insert(ImportFailure::UnsupportedExtension);
        } else if let Some(package) = open(path) {
            return Ok(Some(package));
        } else {
            failure = Some(ImportFailure::UnreadablePackage);
        }
    }

    failure.map_or(Ok(None), Err)
}

fn selected_target_uses_usb(target: Option<&Device>) -> bool {
    target
        .filter(|target| !target.is_mac)
        .and_then(|target| target.usbmuxd_device.as_ref())
        .is_some_and(|device| device.connection_type == Connection::Usb)
}

fn onboarding(
    target: Option<&Device>,
    #[cfg(windows)] recovery: &crate::windows_discovery::Recovery,
    #[cfg(windows)] available: &[Device],
) -> Element<'static, Message> {
    #[cfg(windows)]
    {
        use crate::windows_discovery::{Probe, is_network};
        if recovery.online == Some(false) {
            return onboarding_panel(
                t!("wireless_service_offline"),
                t!("wireless_service_help"),
                None,
            );
        }
        if selected_target_uses_usb(target) {
            return onboarding_panel(t!("welcome_usb_selected"), t!("wireless_usb_help"), None);
        }
        if let Some(device) = target.filter(|d| is_network(d)) {
            let can_probe = recovery.can_probe(device, available);
            let details = if !can_probe {
                t!("wireless_unplug")
            } else {
                match recovery.probe {
                    Probe::Idle => t!("wireless_unverified"),
                    Probe::Checking => t!("wireless_checking"),
                    Probe::Answered => t!("wireless_answered"),
                    Probe::Failed => t!("wireless_failed"),
                }
            };
            let action = can_probe.then(|| {
                button(text(t!("wireless_check")))
                    .on_press_maybe(
                        (recovery.probe != Probe::Checking).then_some(Message::CheckWireless),
                    )
                    .into()
            });
            return onboarding_panel(t!("wireless_detected"), details, action);
        }
    }
    let (heading, instructions) = if selected_target_uses_usb(target) {
        (t!("welcome_usb_selected"), t!("welcome_usb_selected_help"))
    } else {
        (
            t!("welcome_usb_not_selected"),
            t!("welcome_usb_not_selected_help"),
        )
    };

    onboarding_panel(heading, instructions, None)
}

fn onboarding_panel(
    heading: std::borrow::Cow<'static, str>,
    instructions: std::borrow::Cow<'static, str>,
    action: Option<Element<'static, Message>>,
) -> Element<'static, Message> {
    let mut content = column![text(heading).size(14), text(instructions)]
        .spacing(5)
        .width(Fill);
    if let Some(action) = action {
        content = content.push(action);
    }
    container(content)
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

    #[test]
    fn cancel_does_not_create_or_clear_an_import_error() {
        let mut screen = GeneralScreen::new();
        let _ = screen.update(Message::FileSelected(None));
        assert_eq!(screen.import_failure, None);

        let _ = screen.update(Message::FilesDropped(vec!["example.txt".into()]));
        assert_eq!(
            screen.import_failure,
            Some(ImportFailure::UnsupportedExtension)
        );
        let _ = screen.update(Message::FileSelected(None));
        assert_eq!(
            screen.import_failure,
            Some(ImportFailure::UnsupportedExtension)
        );
    }

    #[test]
    fn unsupported_files_are_never_opened_and_unreadable_package_takes_precedence() {
        let paths = ["notes.txt", "broken.ipa", "other.txt"].map(PathBuf::from);
        let mut opened = Vec::new();
        let result = import_first::<()>(paths, |path| {
            opened.push(path);
            None
        });
        assert_eq!(result, Err(ImportFailure::UnreadablePackage));
        assert_eq!(opened, [PathBuf::from("broken.ipa")]);
    }

    #[test]
    fn a_valid_retry_uses_the_first_readable_package_in_the_original_order() {
        let paths = ["broken.ipa", "fresh.TIPA", "later.ipa"].map(PathBuf::from);
        let mut opened = Vec::new();
        let result = import_first(paths, |path| {
            let readable = path.ends_with("fresh.TIPA");
            opened.push(path.clone());
            readable.then_some(path)
        });
        assert_eq!(result, Ok(Some(PathBuf::from("fresh.TIPA"))));
        assert_eq!(
            opened,
            [PathBuf::from("broken.ipa"), PathBuf::from("fresh.TIPA")]
        );
    }

    #[test]
    fn malformed_package_does_not_navigate_and_metadata_only_retry_reaches_review() {
        use iced::futures::{StreamExt, executor::block_on};
        use iced_runtime::{Action, task::into_stream};
        use plume_utils::PlistInfoTrait;
        use std::{fs, io::Write};
        use zip::{ZipWriter, write::SimpleFileOptions};

        let temp = tempfile::tempdir().unwrap();
        let truncated = temp.path().join("truncated.ipa");
        fs::write(&truncated, b"PK\x03\x04").unwrap();

        let missing_metadata = temp.path().join("missing-metadata.ipa");
        ZipWriter::new(fs::File::create(&missing_metadata).unwrap())
            .finish()
            .unwrap();

        let mut screen = GeneralScreen::new();
        for path in [truncated, missing_metadata] {
            let task = screen.update(Message::FileSelected(Some(path)));
            assert!(into_stream(task).is_none());
            assert_eq!(
                screen.import_failure,
                Some(ImportFailure::UnreadablePackage)
            );
        }

        let corrected = temp.path().join("metadata-only.ipa");
        let mut zip = ZipWriter::new(fs::File::create(&corrected).unwrap());
        zip.start_file(
            "Payload/Fixture.app/Info.plist",
            SimpleFileOptions::default(),
        )
        .unwrap();
        let metadata = plist::Dictionary::from_iter([("CFBundleIdentifier", "test.fixture")]);
        let mut xml = Vec::new();
        plist::to_writer_xml(&mut xml, &metadata).unwrap();
        zip.write_all(&xml).unwrap();
        drop(zip.finish().unwrap());

        let task = screen.update(Message::FilesDropped(vec![corrected]));
        let mut stream = into_stream(task).expect("retry should emit a review message");
        let message = block_on(stream.next());
        let Some(Action::Output(Message::NavigateToInstaller(package))) = message else {
            panic!("retry must navigate to review, not install");
        };
        let bundle_identifier = package.get_bundle_identifier();
        let stage = package.package_file().parent().unwrap().to_path_buf();
        let stage_existed = stage.is_dir();
        package.remove_package_stage();
        assert!(stage_existed);
        assert!(!stage.try_exists().unwrap());
        assert_eq!(bundle_identifier.as_deref(), Some("test.fixture"));
        assert_eq!(screen.import_failure, None);
        assert!(block_on(stream.next()).is_none());
    }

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
