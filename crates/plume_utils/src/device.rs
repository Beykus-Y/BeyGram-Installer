use std::fmt;
use std::path::{Component, Path, PathBuf};

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::installation_proxy::InstallationProxyClient;
use idevice::lockdown::LockdownClient;
use idevice::misagent::MisagentClient;
use idevice::provider::UsbmuxdProvider;
use idevice::remote_pairing::{RemotePairingClient, RpPairingFile};
use idevice::rsd::RsdHandshake;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use idevice::utils::installation;
use idevice::{IdeviceService, RemoteXpcClient};
use plume_core::MobileProvision;

use crate::Error;
use crate::options::SignerAppReal;
use idevice::afc::opcode::AfcFopenMode;
use idevice::house_arrest::HouseArrestClient;
use idevice::usbmuxd::UsbmuxdConnection;
use plist::Value;

pub const CONNECTION_LABEL: &str = "plume_info";
pub const INSTALLATION_LABEL: &str = "plume_install";
pub const HOUSE_ARREST_LABEL: &str = "plume_house_arrest";

macro_rules! get_dict_string {
    ($dict:expr, $key:expr) => {
        $dict
            .as_dictionary()
            .and_then(|dict| dict.get($key))
            .and_then(|v| v.as_string())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "".to_string())
    };
}

#[derive(Debug, Clone)]
pub struct Device {
    pub name: String,
    pub udid: String,
    pub device_id: u32,
    pub usbmuxd_device: Option<UsbmuxdDevice>,
    // On x86_64 macs, `is_mac` variable should never be true
    // since its only true if the device is added manually.
    pub is_mac: bool,
}

fn operation_mux_addr() -> UsbmuxdAddr {
    #[cfg(windows)]
    {
        UsbmuxdAddr::default()
    }
    #[cfg(not(windows))]
    {
        UsbmuxdAddr::from_env_var().unwrap_or_default()
    }
}

impl Device {
    #[cfg(windows)]
    pub async fn verify_current_route(&self) -> Result<(), Error> {
        crate::windows_route::verified_lockdown(self, INSTALLATION_LABEL, false)
            .await
            .map(drop)
    }

    pub async fn new(usbmuxd_device: UsbmuxdDevice) -> Self {
        let name = Self::get_name_from_usbmuxd_device(&usbmuxd_device)
            .await
            .unwrap_or_default();

        Device {
            name,
            udid: usbmuxd_device.udid.clone(),
            device_id: usbmuxd_device.device_id.clone(),
            usbmuxd_device: Some(usbmuxd_device),
            is_mac: false,
        }
    }

    async fn get_name_from_usbmuxd_device(device: &UsbmuxdDevice) -> Result<String, Error> {
        let mut lockdown =
            LockdownClient::connect(&device.to_provider(UsbmuxdAddr::default(), CONNECTION_LABEL))
                .await?;
        let values = lockdown.get_value(None, None).await?;
        Ok(get_dict_string!(values, "DeviceName"))
    }

    /// Service clients may open a second connection after starting Lockdown.
    /// On Windows, validate both ends of each such open against the same target.
    #[cfg(windows)]
    fn service_provider(
        &self,
        label: &'static str,
    ) -> Result<crate::windows_route::BoundProvider, Error> {
        crate::windows_route::BoundProvider::new(self, label, || true)
    }

    #[cfg(not(windows))]
    fn service_provider(&self, label: &'static str) -> Result<UsbmuxdProvider, Error> {
        Ok(self
            .usbmuxd_device
            .as_ref()
            .ok_or_else(|| Error::Other("Device is not connected".into()))?
            .to_provider(operation_mux_addr(), label))
    }

    pub async fn installed_apps(&self) -> Result<Vec<SignerAppReal>, Error> {
        let provider = self.service_provider(INSTALLATION_LABEL)?;

        let mut ic = InstallationProxyClient::connect(&provider).await?;
        let apps = ic.get_apps(Some("User"), None).await?;

        let mut found_apps = Vec::new();

        for (bundle_id, info) in apps {
            let app_name = get_app_name_from_info(&info);
            let signer_app = SignerAppReal::from_bundle_identifier_and_name(
                Some(bundle_id.as_str()),
                app_name.as_deref(),
            );

            if signer_app.app.supports_pairing_file_alt()
                && !found_apps
                    .iter()
                    .any(|a: &SignerAppReal| a.bundle_id == signer_app.bundle_id)
            {
                found_apps.push(signer_app);
            }
        }

        Ok(found_apps)
    }

    pub async fn is_app_installed(&self, bundle_id: &str) -> Result<bool, Error> {
        let provider = self.service_provider(INSTALLATION_LABEL)?;

        let mut ic = InstallationProxyClient::connect(&provider).await?;
        let apps = ic.get_apps(Some("User"), None).await?;

        Ok(apps.contains_key(bundle_id))
    }

    pub async fn install_profile(&self, profile: &MobileProvision) -> Result<(), Error> {
        let provider = self.service_provider(INSTALLATION_LABEL)?;

        let mut mc = MisagentClient::connect(&provider).await?;
        mc.install(profile.data.clone()).await?;

        Ok(())
    }

    pub async fn pair(&self) -> Result<(), Error> {
        self.pair_when(|| true).await
    }

    pub async fn pair_when(&self, permitted: impl Fn() -> bool) -> Result<(), Error> {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        #[cfg(not(windows))]
        let mut usbmuxd = UsbmuxdConnection::default().await?;

        #[cfg(not(windows))]
        let provider = self
            .usbmuxd_device
            .clone()
            .unwrap()
            .to_provider(operation_mux_addr(), INSTALLATION_LABEL);

        #[cfg(not(windows))]
        let mut lc = LockdownClient::connect(&provider).await?;
        #[cfg(windows)]
        let mut lc =
            crate::windows_route::verified_lockdown(self, INSTALLATION_LABEL, true).await?;
        let id = uuid::Uuid::new_v4().to_string().to_uppercase();
        #[cfg(not(windows))]
        let buid = usbmuxd.get_buid().await?;
        #[cfg(windows)]
        let buid = crate::windows_route::control_timeout(async {
            crate::windows_route::local_control_mux()
                .await?
                .get_buid()
                .await
        })
        .await?;
        if !permitted() {
            return Err(Error::Other("Selection changed".into()));
        }
        let mut pairing_file = lc.pair(id, buid, None).await?;
        pairing_file.udid = Some(self.udid.clone());
        let pairing_file = pairing_file.serialize()?;

        if !permitted() {
            return Err(Error::Other("Selection changed".into()));
        }
        #[cfg(not(windows))]
        usbmuxd.save_pair_record(&self.udid, pairing_file).await?;
        #[cfg(windows)]
        crate::windows_route::control_timeout(async {
            let mut mux = crate::windows_route::local_control_mux().await?;
            if !permitted() {
                return Err(idevice::IdeviceError::DeviceNotFound);
            }
            mux.save_pair_record(&self.udid, pairing_file).await
        })
        .await?;

        Ok(())
    }

    pub async fn install_pairing_record(
        &self,
        identifier: &String,
        path: &str,
    ) -> Result<(), Error> {
        #[cfg(windows)]
        // This legacy operation is never available over a recovered network route.
        crate::windows_route::verified_lockdown(self, INSTALLATION_LABEL, true).await?;

        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let mut usbmuxd = UsbmuxdConnection::default().await?;
        let provider = self
            .usbmuxd_device
            .clone()
            .unwrap()
            .to_provider(UsbmuxdAddr::default(), HOUSE_ARREST_LABEL);
        let mut pairing_file = usbmuxd.get_pair_record(&self.udid).await?;

        // saving pairing record requires enabling wifi debugging
        // since operations are done over wifi
        let mut lc = LockdownClient::connect(&provider).await?;
        lc.start_session(&pairing_file).await.ok();
        lc.set_value(
            "EnableWifiDebugging",
            true.into(),
            Some("com.apple.mobile.wireless_lockdown"),
        )
        .await
        .ok();

        pairing_file.udid = Some(self.udid.clone());

        let hc = HouseArrestClient::connect(&provider).await?;
        let mut ac = hc.vend_documents(identifier.clone()).await?;
        if let Some(parent) = Path::new(path).parent() {
            let mut current = String::new();
            let has_root = parent.has_root();

            for component in parent.components() {
                if let Component::Normal(dir) = component {
                    if has_root && current.is_empty() {
                        current.push('/');
                    } else if !current.is_empty() && !current.ends_with('/') {
                        current.push('/');
                    }

                    current.push_str(&dir.to_string_lossy());
                    ac.mk_dir(&current).await?;
                }
            }
        }

        let mut f = ac.open(path, AfcFopenMode::Wr).await?;
        f.write_entire(&pairing_file.serialize().unwrap()).await?;

        Ok(())
    }

    pub async fn install_remote_pairing_record(
        &self,
        identifier: &String,
        path: &str,
        path_to_store: PathBuf,
    ) -> Result<(), Error> {
        #[cfg(windows)]
        // This legacy operation is never available over a recovered network route.
        crate::windows_route::verified_lockdown(self, INSTALLATION_LABEL, true).await?;

        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let provider = self
            .usbmuxd_device
            .clone()
            .unwrap()
            .to_provider(UsbmuxdAddr::default(), HOUSE_ARREST_LABEL);

        let pairing_file = self.get_rsd_pairing_file(&provider, path_to_store).await?;

        let hc = HouseArrestClient::connect(&provider).await?;
        let mut ac = hc.vend_documents(identifier.clone()).await?;
        if let Some(parent) = Path::new(path).parent() {
            let mut current = String::new();
            let has_root = parent.has_root();

            for component in parent.components() {
                if let Component::Normal(dir) = component {
                    if has_root && current.is_empty() {
                        current.push('/');
                    } else if !current.is_empty() && !current.ends_with('/') {
                        current.push('/');
                    }

                    current.push_str(&dir.to_string_lossy());
                    ac.mk_dir(&current).await?;
                }
            }
        }

        let mut f = ac.open(path, AfcFopenMode::Wr).await?;
        f.write_entire(&pairing_file.to_bytes()).await?;

        Ok(())
    }

    async fn get_rsd_pairing_file(
        &self,
        provider: &UsbmuxdProvider,
        path: PathBuf,
    ) -> Result<RpPairingFile, Error> {
        if self.udid.is_empty()
            || !self
                .udid
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(Error::Other("Invalid device identifier".into()));
        }
        let pairing_file_path = path.join(format!("plume_{}.plist", self.udid));

        if let Some(record) = plume_secrets::read_or_migrate(&pairing_file_path, |bytes| {
            Ok::<_, Error>(RpPairingFile::from_bytes(bytes)?)
        })? {
            return Ok(record);
        }
        plume_secrets::prepare(&pairing_file_path)?;

        let cdp = CoreDeviceProxy::connect(provider).await?;
        let cdp_port = cdp.tunnel_info().server_rsd_port;
        let cdp_adapter = cdp.create_software_tunnel()?;
        let mut cdp_adapter = cdp_adapter.to_async_handle();

        let cdp_stream = cdp_adapter.connect(cdp_port).await?;
        let cdp_handshake = RsdHandshake::new(cdp_stream).await?;

        let tunnel_service = cdp_handshake
            .services
            .get("com.apple.internal.dt.coredevice.untrusted.tunnelservice")
            .ok_or_else(|| Error::Other("Tunnel service not found".to_string()))?;

        let tunnel_service_stream = cdp_adapter.connect(tunnel_service.port).await?;
        let mut remote_xpc = RemoteXpcClient::new(tunnel_service_stream).await?;
        remote_xpc.do_handshake().await?;
        let _ = remote_xpc.recv_root().await;

        let suffix: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(6)
            .collect();

        let hostname = format!("plume-{}", suffix);

        let mut pairing_file = RpPairingFile::generate(&hostname);
        let mut pairing_client = RemotePairingClient::new(remote_xpc, &hostname, &mut pairing_file);
        pairing_client
            .connect(async |_| "000000".to_string(), ())
            .await?;

        let tunnel_service_stream = cdp_adapter.connect(tunnel_service.port).await?;
        let mut remote_xpc = RemoteXpcClient::new(tunnel_service_stream).await?;
        remote_xpc.do_handshake().await?;
        let _ = remote_xpc.recv_root().await;
        let mut pairing_client = RemotePairingClient::new(remote_xpc, &hostname, &mut pairing_file);
        pairing_client
            .connect(async |_| "000000".to_string(), ())
            .await?;

        let pairing_file_bytes = pairing_file.to_bytes();

        plume_secrets::write(&pairing_file_path, &pairing_file_bytes)?;

        Ok(pairing_file)
    }

    pub async fn install_app<F, Fut>(
        &self,
        app_path: &PathBuf,
        progress_callback: F,
    ) -> Result<(), Error>
    where
        F: FnMut(i32) -> Fut + Send + Clone + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        self.install_app_when(app_path, || true, progress_callback)
            .await
    }

    pub async fn install_app_when<F, Fut>(
        &self,
        app_path: &PathBuf,
        permitted: impl Fn() -> bool + Send + Sync + 'static,
        progress_callback: F,
    ) -> Result<(), Error>
    where
        F: FnMut(i32) -> Fut + Send + Clone + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        if !permitted() {
            return Err(Error::Other("Selection changed".into()));
        }
        #[cfg(windows)]
        let provider =
            crate::windows_route::BoundProvider::new(self, INSTALLATION_LABEL, permitted)?;
        #[cfg(not(windows))]
        let provider = self.service_provider(INSTALLATION_LABEL)?;

        let callback = move |(progress, _): (u64, ())| {
            let mut cb = progress_callback.clone();
            async move {
                cb(progress as i32).await;
            }
        };

        let state = ();

        installation::install_package_with_callback(&provider, app_path, None, callback, state)
            .await?;

        Ok(())
    }
}

fn get_app_name_from_info(info: &Value) -> Option<String> {
    let dict = info.as_dictionary()?;
    dict.get("CFBundleDisplayName")
        .and_then(|value| value.as_string())
        .or_else(|| dict.get("CFBundleName").and_then(|value| value.as_string()))
        .or_else(|| {
            dict.get("CFBundleExecutable")
                .and_then(|value| value.as_string())
        })
        .map(|value| value.to_string())
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}",
            match &self.usbmuxd_device {
                Some(device) => match &device.connection_type {
                    Connection::Usb => "USB",
                    Connection::Network(_) => "WiFi",
                    Connection::Unknown(_) => "Unknown",
                },
                None => "LOCAL",
            },
            self.name
        )
    }
}

pub async fn get_device_for_id(device_id: &str) -> Result<Device, Error> {
    let mut usbmuxd = UsbmuxdConnection::default().await?;
    let usbmuxd_device = usbmuxd
        .get_devices()
        .await?
        .into_iter()
        .find(|d| d.device_id.to_string() == device_id)
        .ok_or_else(|| Error::Other(format!("Device ID {device_id} not found")))?;

    Ok(Device::new(usbmuxd_device).await)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub async fn install_app_mac(app_path: &PathBuf) -> Result<(), Error> {
    use crate::copy_dir_recursively;
    use std::env;
    use tokio::fs;
    use uuid::Uuid;

    let stage_dir = env::temp_dir().join(format!(
        "plume_mac_stage_{}",
        Uuid::new_v4().to_string().to_uppercase()
    ));
    let app_name = app_path
        .file_name()
        .ok_or(Error::Other("Invalid app path".to_string()))?;

    // iOS Apps on macOS need to be wrapped in a special structure, more specifically
    // ```
    // LiveContainer.app
    // ├── WrappedBundle -> Wrapper/LiveContainer.app
    // └── Wrapper
    //     └── LiveContainer.app
    // ```
    // Then install to /Applications/...

    let outer_app_dir = stage_dir.join(app_name);
    let wrapper_dir = outer_app_dir.join("Wrapper");

    fs::create_dir_all(&wrapper_dir).await?;

    copy_dir_recursively(app_path, &wrapper_dir.join(app_name)).await?;

    let wrapped_bundle_path = outer_app_dir.join("WrappedBundle");
    fs::symlink(
        PathBuf::from("Wrapper").join(app_name),
        &wrapped_bundle_path,
    )
    .await?;

    let applications_dir = PathBuf::from("/Applications/iOS");
    fs::create_dir_all(&applications_dir).await?;

    let applications_dir = applications_dir.join(app_name);

    fs::remove_dir_all(&applications_dir).await.ok();

    fs::rename(&outer_app_dir, &applications_dir)
        .await
        .map_err(|_| Error::BundleFailedToCopy(applications_dir.to_string_lossy().into_owned()))?;

    Ok(())
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub async fn install_app_mac(_app_path: &PathBuf) -> Result<(), Error> {
    Ok(())
}
