use std::path::PathBuf;

use auto_launcher::AutoLaunchBuilder;

#[cfg(target_os = "linux")]
use auto_launcher::LinuxLaunchMode;
#[cfg(target_os = "macos")]
use auto_launcher::MacOSLaunchMode;
#[cfg(target_os = "windows")]
use auto_launcher::WindowsEnableMode;

pub(crate) const TRAY_ONLY_ARG: &str = "--tray";

pub(crate) fn start_in_tray_from_args() -> bool {
    std::env::args().any(|arg| arg == "--tray")
}

pub(crate) fn auto_start_enabled() -> bool {
    build_auto_launcher()
        .and_then(|launcher| launcher.is_enabled().map_err(|e| e.to_string()))
        .unwrap_or(false)
}

pub(crate) fn set_auto_start_enabled(enabled: bool) -> Result<(), String> {
    let launcher = build_auto_launcher()?;

    if enabled {
        launcher.enable().map_err(|e| e.to_string())
    } else {
        launcher.disable().map_err(|e| e.to_string())
    }
}

fn build_auto_launcher() -> Result<auto_launcher::AutoLaunch, String> {
    let app_path = resolve_app_path().map_err(|e| format!("Failed to resolve app path: {e}"))?;
    let app_path_string = app_path.to_string_lossy().to_string();

    let mut builder = AutoLaunchBuilder::new();
    builder.set_app_name(crate::APP_NAME);
    builder.set_app_path(&app_path_string);
    builder.set_args(&[TRAY_ONLY_ARG]);

    #[cfg(target_os = "macos")]
    builder.set_macos_launch_mode(MacOSLaunchMode::LaunchAgent);

    #[cfg(target_os = "windows")]
    builder.set_windows_enable_mode(WindowsEnableMode::CurrentUser);

    #[cfg(target_os = "linux")]
    builder.set_linux_launch_mode(LinuxLaunchMode::XdgAutostart);

    builder.build().map_err(|e| e.to_string())
}

fn resolve_app_path() -> Result<PathBuf, std::io::Error> {
    std::env::current_exe()
}

#[cfg(any(windows, test))]
pub(crate) fn with_windows_owner<G, E, T>(
    acquired: Result<G, E>,
    is_primary: impl FnOnce(&G) -> bool,
    start: impl FnOnce() -> T,
    duplicate: impl FnOnce() -> T,
) -> Result<T, E> {
    let owner = acquired?;
    if !is_primary(&owner) {
        return Ok(duplicate());
    }
    let outcome = start();
    drop(owner); // retain the OS owner for the entire foreground/tray lifetime
    Ok(outcome)
}

#[cfg(test)]
mod exclusive_start_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn unavailable_owner_does_not_start_or_wake_another_instance() {
        let unavailable = Err::<(), _>("fixture: mutex unavailable");
        let value = with_windows_owner(
            unavailable,
            |_| panic!("no guard"),
            || panic!("started"),
            || panic!("notified"),
        );
        assert_eq!(value, Err::<(), _>("fixture: mutex unavailable"));
    }

    #[test]
    fn starts_only_the_owner_and_keeps_its_guard_until_exit() {
        struct Guard<'a>(&'a Cell<bool>);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let live = Cell::new(true);
        assert_eq!(
            with_windows_owner(
                Ok::<_, ()>(Guard(&live)),
                |_| true,
                || {
                    assert!(live.get());
                    7
                },
                || panic!("not a duplicate")
            ),
            Ok(7)
        );
        assert!(!live.get());
        assert_eq!(
            with_windows_owner(
                Ok::<_, ()>(()),
                |_| false,
                || panic!("duplicate started"),
                || 19
            ),
            Ok(19)
        );
    }
    /// The child is only the Rust test harness. No GUI, daemon, IPC listener,
    /// autostart entry, pairing material, or user account is involved.
    #[cfg(windows)]
    #[test]
    fn windows_second_process_is_not_admitted_while_fixture_owner_lives() {
        use single_instance::SingleInstance;
        const ENV: &str = "BEYGRAM_QA_FIXTURE_INSTANCE";
        const PREFIX: &str = "BeyGram-Installer-qa-owner-";
        const MARKER: &str = "fixture observed other owner";
        if let Ok(key) = std::env::var(ENV) {
            assert!(key.starts_with(PREFIX));
            let out = with_windows_owner(
                SingleInstance::new(&key),
                SingleInstance::is_single,
                || "unexpected owner",
                || MARKER,
            )
            .expect("read temporary Windows owner");
            assert_eq!(out, MARKER);
            println!("{MARKER}");
            return;
        }
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let key = format!("{PREFIX}{}-{unique}", std::process::id());
        let owner = SingleInstance::new(&key).expect("acquire temporary Windows owner");
        assert!(owner.is_single());
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "startup::exclusive_start_tests::windows_second_process_is_not_admitted_while_fixture_owner_lives", "--nocapture"])
            .env(ENV, &key)
            .output().expect("run second copy of this test harness");
        assert!(
            child.status.success(),
            "child test failed: {:?}",
            child.status
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains(MARKER));
        drop(owner);
        let next = SingleInstance::new(&key).expect("acquire released owner");
        assert!(next.is_single());
    }
}
