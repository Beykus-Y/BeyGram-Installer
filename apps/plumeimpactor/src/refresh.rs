use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::Utc;
use plume_core::{
    AnisetteConfiguration, CertificateIdentity, MobileProvision, developer::DeveloperSession,
};
use plume_store::{AccountStore, RefreshDevice};
use plume_utils::{Bundle, Device, Signer, SignerMode, SignerOptions};

use crate::defaults::get_data_path;

pub type ConnectedDevices = Arc<Mutex<HashMap<String, Device>>>;

/// Only fixed stages cross the refresh diagnostic boundary. Never attach upstream errors.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RefreshFailure {
    #[error("Account storage is unavailable; check the system credential store")]
    AccountStore,
    #[error("Could not start the refresh task")]
    TaskRegistry,
    #[error("The saved account is missing; select an account in Settings")]
    MissingAccount,
    #[error("Could not start the Apple developer session")]
    DeveloperSession,
    #[error("Could not list Apple developer teams")]
    ListTeams,
    #[error("The account has no available Apple developer team")]
    MissingTeam,
    #[error("Could not prepare the signing identity")]
    SigningIdentity,
    #[error("Apple certificate quota reached; ask the team owner to free a slot before retrying")]
    CertificateQuota,
    #[error("Could not check the app on the selected device")]
    CheckInstalled,
    #[error("Could not register the selected device")]
    RegisterDevice,
    #[error("Could not read the app bundle")]
    ReadBundle,
    #[error("Could not register the app bundle")]
    RegisterBundle,
    #[error("Could not sign the app bundle")]
    SignBundle,
    #[error("Could not install the refreshed app")]
    InstallApp,
    #[error("Could not install the refreshed provisioning profile")]
    InstallProfile,
    #[error("Could not read the app's embedded provisioning profile")]
    ReadProfile,
    #[error("Could not save the refresh schedule")]
    SaveSchedule,
}

impl RefreshFailure {
    fn signing_identity(error: plume_core::Error) -> Self {
        match error {
            plume_core::Error::DevelopmentCertificateQuota => Self::CertificateQuota,
            _ => Self::SigningIdentity,
        }
    }
}

struct RefreshGuard {
    udid: String,
    tasks: Arc<Mutex<HashSet<String>>>,
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.remove(&self.udid);
            log::debug!("Released device refresh lock");
        }
    }
}

pub struct RefreshDaemon {
    store_path: std::path::PathBuf,
    connected_devices: ConnectedDevices,
    active_tasks: Arc<Mutex<HashSet<String>>>,
    check_interval: Duration,
}

impl RefreshDaemon {
    pub fn new() -> Self {
        Self {
            store_path: get_data_path().join("accounts.json"),
            connected_devices: Arc::new(Mutex::new(HashMap::new())),
            active_tasks: Arc::new(Mutex::new(HashSet::new())),
            check_interval: Duration::from_secs(60 * 3), // Check every 3 minutes
        }
    }

    pub fn connected_devices(&self) -> ConnectedDevices {
        self.connected_devices.clone()
    }

    pub fn spawn(self) -> thread::JoinHandle<()> {
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();

            loop {
                if let Err(e) = rt.block_on(self.check_and_refresh()) {
                    log::error!("Refresh daemon error: {}", e);
                    notify_rust::Notification::new()
                        .summary("Impactor")
                        .body(&format!("Failed to refresh: {}", e))
                        .show()
                        .ok();
                }

                thread::sleep(self.check_interval);
            }
        })
    }

    async fn check_and_refresh(&self) -> Result<(), RefreshFailure> {
        let store = AccountStore::load(&Some(self.store_path.clone()))
            .await
            .map_err(|_| RefreshFailure::AccountStore)?;

        let now = Utc::now();

        for (udid, refresh_device) in store.refreshes() {
            for app in &refresh_device.apps {
                if app.scheduled_refresh <= now {
                    // We check for active tasks here to prevent the background loop
                    // from even starting a wait if a manual refresh is already running.
                    if self.is_busy(udid) {
                        log::info!("A refresh is already in progress for the device");
                        continue;
                    }

                    log::info!("An app is due for refresh");

                    let device = self
                        .connected_devices
                        .lock()
                        .ok()
                        .and_then(|devices| devices.get(udid).cloned());

                    let Some(device) = device else {
                        log::debug!(
                            "A device due for refresh is disconnected. Retrying in {} seconds.",
                            self.check_interval.as_secs()
                        );
                        continue;
                    };

                    let refresh = self.refresh_app(&store, refresh_device, app, &device);
                    if let Err(failure) = refresh.await {
                        log::error!("Background app refresh failed: {failure}");
                    }
                }
            }
        }

        Ok(())
    }

    fn is_busy(&self, udid: &str) -> bool {
        self.active_tasks
            .lock()
            .map(|t| t.contains(udid))
            .unwrap_or(false)
    }

    pub(crate) async fn refresh_app(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
        device: &Device,
    ) -> Result<(), RefreshFailure> {
        // Try to acquire the lock for this UDID.
        {
            let mut tasks = self
                .active_tasks
                .lock()
                .map_err(|_| RefreshFailure::TaskRegistry)?;
            if tasks.contains(&device.udid) {
                log::warn!("Skipped duplicate refresh");
                return Ok(());
            }
            tasks.insert(device.udid.clone());
        }

        // lock is released when this function returns
        let _guard = RefreshGuard {
            udid: device.udid.clone(),
            tasks: self.active_tasks.clone(),
        };

        log::info!("Starting app refresh");

        notify_rust::Notification::new()
            .summary("Impactor")
            .body("Started refreshing an app")
            .show()
            .ok();

        let account = store
            .get_account(&refresh_device.account)
            .ok_or(RefreshFailure::MissingAccount)?;

        let session = DeveloperSession::new(
            account.adsid().clone(),
            account.xcode_gs_token().clone(),
            AnisetteConfiguration::default().set_configuration_path(get_data_path()),
        )
        .await
        .map_err(|_| RefreshFailure::DeveloperSession)?;

        let teams_response = session
            .qh_list_teams()
            .await
            .map_err(|_| RefreshFailure::ListTeams)?;

        if teams_response.teams.is_empty() {
            return Err(RefreshFailure::MissingTeam);
        }

        let team_id = if account.team_id().is_empty() {
            &teams_response.teams[0].team_id
        } else {
            account.team_id()
        };

        let identity_is_new = {
            let identity = CertificateIdentity::new_with_session(
                &session,
                get_data_path(),
                None,
                team_id,
                None,
            )
            .await
            .map_err(RefreshFailure::signing_identity)?;
            identity.new
        };

        let is_installed = if let Some(bundle_id) = app.bundle_id.as_deref() {
            device
                .is_app_installed(bundle_id)
                .await
                .map_err(|_| RefreshFailure::CheckInstalled)?
        } else {
            false
        };

        // Determine if we need to reinstall:
        // - Mac devices always need reinstalling
        // - If the identity is new, we need to reinstall
        // - If the app is not installed, we need to reinstall
        // - If the app is installed and identity is not new, we can just update profiles
        let needs_reinstall = device.is_mac || identity_is_new || !is_installed;

        if needs_reinstall {
            self.resign_and_reinstall(app, device, &session, team_id)
                .await?;
        } else {
            log::info!(
                "Certificate exists and app is installed, updating provisioning profiles..."
            );
            self.update_provisioning_profiles(app, device, &session, team_id)
                .await?;
        }

        self.update_refresh_schedule(store, refresh_device, app)
            .await?;

        log::info!("App refresh succeeded");

        notify_rust::Notification::new()
            .summary("Impactor")
            .body("App refresh succeeded")
            .show()
            .ok();

        Ok(())
    }

    async fn resign_and_reinstall(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), RefreshFailure> {
        let team_id_string = team_id.to_string();
        session
            .qh_ensure_device(&team_id_string, &device.name, &device.udid)
            .await
            .map_err(|_| RefreshFailure::RegisterDevice)?;

        let bundle =
            Bundle::new(app.path.clone()).map_err(|_| RefreshFailure::ReadBundle)?;

        let options = SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        };

        let team_id_string = team_id.to_string();
        let signing_identity = CertificateIdentity::new_with_session(
            session,
            get_data_path(),
            None,
            &team_id_string,
            None,
        )
        .await
        .map_err(RefreshFailure::signing_identity)?;

        let mut signer = Signer::new(Some(signing_identity), options);

        signer
            .register_bundle(&bundle, session, &team_id.to_string(), true)
            .await
            .map_err(|_| RefreshFailure::RegisterBundle)?;

        signer
            .sign_bundle(&bundle)
            .await
            .map_err(|_| RefreshFailure::SignBundle)?;

        if !device.is_mac {
            device
                .install_app(&app.path, |_| async {})
                .await
                .map_err(|_| RefreshFailure::InstallApp)?;
        } else {
            plume_utils::install_app_mac(&app.path)
                .await
                .map_err(|_| RefreshFailure::InstallApp)?;
        }

        Ok(())
    }

    async fn update_provisioning_profiles(
        &self,
        app: &plume_store::RefreshApp,
        device: &Device,
        session: &DeveloperSession,
        team_id: &str,
    ) -> Result<(), RefreshFailure> {
        let bundle =
            Bundle::new(app.path.clone()).map_err(|_| RefreshFailure::ReadBundle)?;

        let options = SignerOptions {
            mode: SignerMode::Pem,
            ..Default::default()
        };

        let mut signer = Signer::new(None, options);

        signer
            .register_bundle(&bundle, session, &team_id.to_string(), true)
            .await
            .map_err(|_| RefreshFailure::RegisterBundle)?;

        for provision in &signer.provisioning_files {
            device
                .install_profile(provision)
                .await
                .map_err(|_| RefreshFailure::InstallProfile)?;
        }

        Ok(())
    }

    async fn update_refresh_schedule(
        &self,
        store: &AccountStore,
        refresh_device: &RefreshDevice,
        app: &plume_store::RefreshApp,
    ) -> Result<(), RefreshFailure> {
        let embedded_prov_path = app.path.join("embedded.mobileprovision");
        if !embedded_prov_path.exists() {
            return Err(RefreshFailure::ReadProfile);
        }

        let provision = MobileProvision::load_with_path(&embedded_prov_path)
            .map_err(|_| RefreshFailure::ReadProfile)?;

        let expiration_date = provision.expiration_date().clone();
        let scheduled_refresh = expiration_date
            .to_xml_format()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap_or_else(|_| Utc::now() + chrono::Duration::days(4));
        let scheduled_refresh = scheduled_refresh - chrono::Duration::days(3);

        let mut latest = AccountStore::load(&store.path())
            .await
            .map_err(|_| RefreshFailure::AccountStore)?;
        let Some(mut updated_device) = latest.get_refresh_device(&refresh_device.udid).cloned()
        else {
            return Ok(());
        };
        let Some(existing_app) = updated_device
            .apps
            .iter_mut()
            .find(|entry| entry.path == app.path)
        else {
            return Ok(());
        };
        existing_app.scheduled_refresh = scheduled_refresh;

        latest
            .add_or_update_refresh_device(updated_device)
            .await
            .map_err(|_| RefreshFailure::SaveSchedule)?;

        log::info!("Next refresh scheduled for: {}", scheduled_refresh);

        Ok(())
    }
}

pub fn spawn_refresh_daemon() -> (thread::JoinHandle<()>, ConnectedDevices) {
    let daemon = RefreshDaemon::new();
    let devices = daemon.connected_devices();
    let handle = daemon.spawn();
    (handle, devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_failure_reports_the_stage_without_upstream_data() {
        let marker = "tester@example.invalid /private/fixture pairing-fixture key-fixture";
        let from_certificate =
            RefreshFailure::signing_identity(plume_core::Error::Certificate(marker.into()));
        let from_http = RefreshFailure::signing_identity(plume_core::Error::GeneralHttpError {
            url: format!("https://example.invalid/?access_token={marker}"),
            status: 403,
        });
        for failure in [from_certificate, from_http] {
            assert_eq!(
                failure.to_string(),
                "Could not prepare the signing identity"
            );
            assert_eq!(format!("{failure:?}"), "SigningIdentity");
        }
    }

    #[test]
    fn certificate_quota_keeps_the_team_owner_remedy() {
        let quota = plume_core::Error::DevelopmentCertificateQuota;
        let failure = RefreshFailure::signing_identity(quota);
        assert!(matches!(failure, RefreshFailure::CertificateQuota));
        assert!(failure.to_string().contains("team owner"));
    }
}
