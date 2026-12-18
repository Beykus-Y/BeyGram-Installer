use iced::widget::{button, column, container, row, rule, scrollable, text, toggler};
use iced::{Center, Color, Element, Task};
use rust_i18n::t;

use crate::appearance;
use crate::defaults::get_data_path;
use plume_utils::{Device, SignerAppReal};
use std::collections::HashMap;

#[derive(Debug, Clone)]
struct StatusMessage {
    text: String,
    is_error: bool,
}

impl StatusMessage {
    fn success(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }

    fn color(&self) -> Color {
        if self.is_error {
            Color::from_rgb(0.9, 0.2, 0.2)
        } else {
            Color::from_rgb(0.2, 0.8, 0.4)
        }
    }
}

#[allow(unused)]
#[derive(Debug, Clone)]
pub enum Message {
    RefreshApps(bool),
    AppsLoaded(Result<Vec<SignerAppReal>, String>),
    InstallPairingFile(SignerAppReal),
    Trust,
    PairResult(Result<(), String>),
    InstallPairingResult(String, Result<(), String>),
    ToggleRPPairing(bool),
}

#[derive(Debug, Clone)]
pub struct Scope(std::sync::Weak<()>);
impl Scope {
    pub fn live(&self) -> bool {
        self.0.strong_count() > 0
    }
}

#[derive(Debug)]
pub struct UtilitiesScreen {
    owner: std::sync::Arc<()>,
    device: Option<Device>,
    installed_apps: Vec<SignerAppReal>,
    status_message: Option<StatusMessage>,
    app_statuses: HashMap<String, StatusMessage>,
    loading: bool,
    trust_loading: bool,
    pub rppairing_enabled: bool,
}

impl UtilitiesScreen {
    pub fn new(device: Option<Device>) -> Self {
        let mut screen = Self {
            owner: std::sync::Arc::new(()),
            device,
            installed_apps: Vec::new(),
            status_message: None,
            app_statuses: HashMap::new(),
            loading: false,
            trust_loading: false,
            rppairing_enabled: false,
        };

        if screen.device.as_ref().map(|d| d.is_mac).unwrap_or(false) {
            screen.status_message = Some(StatusMessage::error(t!(
                "utilities_mac_devices_not_supported"
            )));
        }

        screen
    }

    pub fn scope(&self) -> Scope {
        Scope(std::sync::Arc::downgrade(&self.owner))
    }
    pub fn retire(&mut self) {
        self.owner = std::sync::Arc::new(());
    }
    pub fn accepts(&self, stamp: &Scope) -> bool {
        self.scope().0.ptr_eq(&stamp.0)
    }

    pub fn update_scoped(&mut self, stamp: &Scope, message: Message) -> Task<Message> {
        if !self.accepts(stamp) {
            return Task::none();
        }
        self.update(message)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let stamp = self.scope();
        match message {
            Message::RefreshApps(_) => {
                #[cfg(windows)]
                if !self.can_request_trust() {
                    return Task::none();
                }
                self.loading = true;
                self.status_message = None;
                self.app_statuses.clear();
                if let Some(device) = &self.device {
                    if device.is_mac {
                        return Task::none();
                    }

                    let device = device.clone();
                    let (tx, rx) = std::sync::mpsc::sync_channel(1);

                    std::thread::spawn(move || {
                        let rt = tokio::runtime::Runtime::new().unwrap();
                        let result = rt.block_on(async move {
                            if !stamp.live() {
                                return Err("Selection changed".into());
                            }
                            device
                                .installed_apps()
                                .await
                                .map_err(|e| format!("Failed to load apps: {}", e))
                        });
                        let _ = tx.send(result);
                    });

                    Task::perform(
                        async move {
                            std::thread::spawn(move || {
                                rx.recv()
                                    .unwrap_or_else(|_| Err("Failed to receive result".to_string()))
                            })
                            .join()
                            .unwrap()
                        },
                        Message::AppsLoaded,
                    )
                } else {
                    Task::done(Message::AppsLoaded(Err("No device connected".to_string())))
                }
            }
            Message::AppsLoaded(result) => {
                self.loading = false;
                match result {
                    Ok(apps) => {
                        self.installed_apps = apps;
                        self.status_message = None;
                    }
                    Err(e) => {
                        self.status_message = Some(StatusMessage::error(e));
                        self.installed_apps.clear();
                    }
                }
                Task::none()
            }
            Message::InstallPairingFile(app) => {
                #[cfg(windows)]
                if !self.can_request_trust() {
                    return Task::none();
                }
                if let Some(device) = &self.device {
                    let device = device.clone();
                    let bundle_id = app.bundle_id.clone().unwrap_or_default();
                    let pairing_path = app.app.pairing_file_path().unwrap_or_default();
                    let app_key = Self::app_key(&app);
                    let (tx, rx) = std::sync::mpsc::sync_channel(1);

                    let rppairing_enabled = self.rppairing_enabled;

                    std::thread::spawn(move || {
                        let rt = tokio::runtime::Runtime::new().unwrap();
                        let result = rt.block_on(async move {
                            #[cfg(windows)]
                            device
                                .verify_current_route()
                                .await
                                .map_err(|_| "Device changed".to_owned())?;
                            if !stamp.live() {
                                return Err("Selection changed".into());
                            }
                            if rppairing_enabled {
                                device
                                    .install_remote_pairing_record(
                                        &bundle_id,
                                        &pairing_path,
                                        get_data_path(),
                                    )
                                    .await
                                    .map_err(|e| {
                                        format!("Failed to install remote pairing record: {}", e)
                                    })
                            } else {
                                device
                                    .install_pairing_record(&bundle_id, &pairing_path)
                                    .await
                                    .map_err(|e| format!("Failed to install pairing record: {}", e))
                            }
                        });
                        let _ = tx.send(result);
                    });

                    Task::perform(
                        async move {
                            std::thread::spawn(move || {
                                rx.recv()
                                    .unwrap_or_else(|_| Err("Failed to receive result".to_string()))
                            })
                            .join()
                            .unwrap()
                        },
                        move |result| Message::InstallPairingResult(app_key, result),
                    )
                } else {
                    Task::none()
                }
            }
            Message::Trust => {
                if self.trust_loading || !self.can_request_trust() {
                    return Task::none();
                }
                self.trust_loading = true;
                self.status_message = None;
                if let Some(device) = &self.device {
                    let device = device.clone();
                    let (tx, rx) = std::sync::mpsc::sync_channel(1);

                    std::thread::spawn(move || {
                        let rt = tokio::runtime::Runtime::new().unwrap();
                        let result = rt.block_on(async move {
                            device
                                .pair_when(|| stamp.live())
                                .await
                                .map_err(|e| format!("Failed to pair: {}", e))
                        });
                        let _ = tx.send(result);
                    });

                    Task::perform(
                        async move {
                            std::thread::spawn(move || {
                                rx.recv()
                                    .unwrap_or_else(|_| Err("Failed to receive result".to_string()))
                            })
                            .join()
                            .unwrap()
                        },
                        Message::PairResult,
                    )
                } else {
                    Task::none()
                }
            }
            Message::PairResult(result) => {
                self.trust_loading = false;
                match result {
                    Ok(_) => {
                        self.status_message =
                            Some(StatusMessage::success(t!("utilities_paired_success")));
                    }
                    Err(e) => {
                        self.status_message = Some(StatusMessage::error(e));
                    }
                }
                Task::none()
            }
            Message::InstallPairingResult(app_key, result) => {
                let status = match result {
                    Ok(_) => StatusMessage::success(t!("utilities_device_paired_success")),
                    Err(e) => StatusMessage::error(e),
                };
                self.app_statuses.insert(app_key, status);
                Task::none()
            }
            Message::ToggleRPPairing(enabled) => {
                #[cfg(windows)]
                if !self.can_request_trust() {
                    return Task::none();
                }
                self.rppairing_enabled = enabled;
                Task::perform(async move { Message::RefreshApps(enabled) }, |msg| msg)
            }
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        let mut content = column![].spacing(appearance::THEME_PADDING);

        if let Some(ref device) = self.device {
            content = content.push(
                column![
                    text(format!("Name: {}", device.name)),
                    text(format!("UDID: {}", device.udid)),
                ]
                .spacing(4),
            );
        } else {
            content = content.push(
                text(t!("utilities_no_device_connected")).color(Color::from_rgb(0.7, 0.7, 0.7)),
            );
        }

        if let Some(ref status) = self.status_message {
            content = content.push(text(&status.text).size(14).color(status.color()));
        }

        if self.device.is_some() && !self.device.as_ref().unwrap().is_mac {
            let refresh_button_text = if self.loading {
                t!("utilities_loading")
            } else {
                t!("utilities_refresh_installed_apps")
            };

            let trust_button_text = if self.trust_loading {
                t!("utilities_pairing")
            } else if !self.can_request_trust() {
                t!("wireless_pair_usb_only")
            } else {
                t!("utilities_trust_device")
            };

            content = content.push(
                row![
                    button(text(trust_button_text).align_x(Center))
                        .on_press_maybe(if self.trust_loading || !self.can_request_trust() {
                            None
                        } else {
                            Some(Message::Trust)
                        })
                        .style(appearance::s_button)
                        .width(iced::Length::Fill),
                    button(text(refresh_button_text).align_x(Center))
                        .on_press_maybe(
                            if self.loading || (cfg!(windows) && !self.can_request_trust()) {
                                None
                            } else {
                                Some(Message::RefreshApps(self.rppairing_enabled))
                            }
                        )
                        .style(appearance::s_button)
                        .width(iced::Length::Fill),
                ]
                .spacing(appearance::THEME_PADDING),
            );
        }

        #[cfg(windows)]
        if !self.can_request_trust() {
            if self.device.is_some() {
                content = content.push(text(t!("wireless_legacy_requires_usb")).size(14));
            }
            return container(scrollable(content)).into();
        }
        let toggle = toggler(self.rppairing_enabled)
            .label(t!("utilities_use_remote_pairing"))
            .on_toggle(Message::ToggleRPPairing);

        content = content.push(toggle);

        if !self.installed_apps.is_empty() {
            content = content
                .push(container(rule::horizontal(1)).padding([appearance::THEME_PADDING, 0.0]));

            let mut apps_list = column![].spacing(4);

            for app in &self.installed_apps {
                let app_key = Self::app_key(app);
                let mut app_row = column![
                    row![
                        text(format!(
                            "{} ({})",
                            app.app.to_string(),
                            app.bundle_id.clone().unwrap_or("???".to_string())
                        ))
                        .size(14)
                        .width(iced::Length::Fill),
                        button(text(t!("utilities_install_pairing")).align_x(Center))
                            .on_press(Message::InstallPairingFile(app.clone()))
                            .style(appearance::s_button)
                    ]
                    .spacing(appearance::THEME_PADDING)
                    .align_y(Center)
                ]
                .spacing(4);

                if let Some(status) = self.app_statuses.get(&app_key) {
                    app_row = app_row.push(text(&status.text).size(13).color(status.color()));
                }

                apps_list = apps_list.push(app_row);
            }

            content = content.push(apps_list);
        }

        container(scrollable(content)).into()
    }

    pub(super) fn can_request_trust(&self) -> bool {
        let Some(device) = self.device.as_ref().filter(|d| !d.is_mac) else {
            return false;
        };
        #[cfg(windows)]
        {
            crate::windows_discovery::is_usb(device)
        }
        #[cfg(not(windows))]
        {
            let _ = device;
            true
        }
    }

    fn app_key(app: &SignerAppReal) -> String {
        app.bundle_id.clone().unwrap_or_else(|| app.app.to_string())
    }
}

#[cfg(all(test, windows))]
mod wireless_tests {
    use super::*;
    use idevice::usbmuxd::{Connection, UsbmuxdDevice};
    use std::net::Ipv4Addr;

    #[test]
    fn only_a_usb_target_can_request_initial_trust() {
        let screen = |transport| {
            let record = UsbmuxdDevice {
                udid: "test-phone".into(),
                device_id: 7,
                connection_type: transport,
            };
            UtilitiesScreen::new(Some(Device {
                name: "test".into(),
                udid: record.udid.clone(),
                device_id: record.device_id,
                usbmuxd_device: Some(record),
                is_mac: false,
            }))
        };
        assert!(screen(Connection::Usb).can_request_trust());
        let wifi = Connection::Network(Ipv4Addr::LOCALHOST.into());
        let mut network = screen(wifi);
        assert!(!network.can_request_trust());
        let target = network.scope();
        let _ = network.update_scoped(&target, Message::RefreshApps(true));
        let _ = network.update_scoped(&target, Message::ToggleRPPairing(true));
        assert!(!network.loading && !network.rppairing_enabled);
        assert!(!UtilitiesScreen::new(None).can_request_trust());
    }
    #[test]
    fn retired_result_and_action_do_not_populate_or_authorize_another_screen() {
        let fake = |id: u32| Device {
            name: "Synthetic phone".into(),
            udid: format!("fixture-{id}"),
            device_id: id,
            usbmuxd_device: None,
            is_mac: false,
        };
        let a = UtilitiesScreen::new(Some(fake(1)));
        let mut b = UtilitiesScreen::new(Some(fake(2)));
        let old = a.scope();
        let _ = b.update_scoped(&old, Message::AppsLoaded(Err("stale".into())));
        let _ = b.update_scoped(&old, Message::PairResult(Ok(())));
        let _ = b.update_scoped(&old, Message::InstallPairingResult("old".into(), Ok(())));
        let _ = b.update_scoped(&old, Message::Trust);
        assert!(b.status_message.is_none() && b.app_statuses.is_empty() && !b.trust_loading);
        drop(a);
        assert!(!old.live());
        let current = b.scope();
        let _ = b.update_scoped(&current, Message::PairResult(Err("current".into())));
        assert_eq!(b.status_message.as_ref().unwrap().text, "current");
        b.retire();
        assert!(!current.live());
    }
}
