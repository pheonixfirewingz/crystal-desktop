//! What each dialog's confirm button does: check the answer, then act on
//! it or reopen the dialog with what is wrong.
use super::{ChooserTarget, Dialog, Refract, check_proxy, printer_address};
use crate::admin::SecretString;
use crystal_config::{KeyCombo, ShortcutAction, WallpaperWindow, WindowRule};
use crystal_ui::dbus::nm::{EapMethod, Secret, Security, SignIn};
use crystal_ui::widgets::TextField;

impl Refract {
    pub(super) fn confirm_dialog(&mut self) {
        let text = self.field.as_ref().map(TextField::take_text);
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.field = None;
        match dialog {
            Dialog::WifiPassword {
                ssid, hidden, hint, ..
            } => self.confirm_wifi_password(ssid, hidden, hint, text),
            Dialog::WifiSignIn {
                ssid,
                hidden,
                method,
                unchecked,
                ..
            } => self.confirm_wifi_sign_in(ssid, hidden, method, unchecked),
            Dialog::HiddenNetwork { security, .. } => self.confirm_hidden_network(security),
            Dialog::RemoveVpn { path, .. } => {
                self.status = self.hardware.remove_vpn(&path).err().map(|e| e.to_string());
            }
            Dialog::VpnSignIn { path, id, .. } => self.confirm_vpn_sign_in(path, id),
            Dialog::Hotspot { .. } => self.confirm_hotspot(),
            Dialog::Proxy { key, .. } => {
                let text = text.unwrap_or_default().trim().to_owned();
                if let Err(error) = check_proxy(key, &text) {
                    self.open_proxy(key, Some(error.into()), Some(text));
                    return;
                }
                self.save(key, text);
            }
            Dialog::Pairing => {
                self.status = self
                    .hardware
                    .answer_agent(true, text.as_deref())
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::Forget(ssid) => {
                self.status = self
                    .hardware
                    .forget_wifi(&ssid)
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::RemoveDevice(path) => {
                self.status = self
                    .hardware
                    .bluetooth_device(&path, crate::hardware::DeviceAction::Remove)
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::EmptyTrash { .. } => {
                if let Some(storage) = &mut self.hardware.storage {
                    self.status = Some("Emptying Trash…".into());
                    storage.start_empty_trash();
                }
            }
            Dialog::CleanTemp { .. } => {
                if let Some(storage) = &mut self.hardware.storage {
                    self.status = Some("Cleaning temporary files…".into());
                    storage.start_clean_temp();
                }
            }
            Dialog::RunUpdates { .. } => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.run_updates();
                }
            }
            Dialog::RestartForUpdate => self.restart_for_update(),
            Dialog::UninstallPackage {
                name,
                id,
                source,
                scope,
            } => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.uninstall_package(name, id, source, scope);
                }
            }
            Dialog::OwnPassword { .. } => self.confirm_own_password(),
            Dialog::SetPassword { user, .. } => self.confirm_set_password(user),
            Dialog::AddUser { admin, .. } => self.confirm_add_user(admin),
            Dialog::RemoveUser(user) => {
                self.start_account_job(crate::accounts::Job::Remove { user });
            }
            Dialog::DiskPassword { .. } => self.confirm_disk_password(),
            Dialog::AddPrinter { .. } => self.confirm_add_printer(),
            Dialog::AddDateRule { .. } => {
                self.confirm_schedule_rule(text, WallpaperWindow::parse_date_dialog, |error| {
                    Dialog::AddDateRule { error }
                })
            }
            Dialog::AddTimeRule { .. } => {
                self.confirm_schedule_rule(text, WallpaperWindow::parse_time_dialog, |error| {
                    Dialog::AddTimeRule { error }
                })
            }
            Dialog::AddWindowRule { .. } => self.confirm_window_rule(),
            Dialog::EditShortcut {
                action,
                conflict_combo,
                ..
            } => self.confirm_edit_shortcut(action, conflict_combo, text),
        }
    }

    /// Joins with the typed password, or asks again for an empty one.
    fn confirm_wifi_password(
        &mut self,
        ssid: String,
        hidden: bool,
        hint: Option<Security>,
        text: Option<String>,
    ) {
        let password = SecretString::new(text.unwrap_or_default());
        if password.as_str().is_empty() {
            self.open_dialog(
                Dialog::WifiPassword {
                    ssid,
                    hidden,
                    hint,
                    error: Some("Enter the network's password".into()),
                },
                Some(TextField::password()),
            );
            return;
        }
        self.join(ssid, Secret::Password(password.as_str()), hidden, hint);
    }

    /// Joins a WPA-Enterprise network once the sign-in is complete.
    fn confirm_wifi_sign_in(
        &mut self,
        ssid: String,
        hidden: bool,
        method: EapMethod,
        unchecked: bool,
    ) {
        let mut texts = self.take_form().into_iter();
        let identity = texts.next().unwrap_or_default().trim().to_owned();
        let password = SecretString::new(texts.next().unwrap_or_default());
        let domain = texts.next().unwrap_or_default();
        let missing = if identity.is_empty() || password.as_str().is_empty() {
            Some("Enter your user name and password")
        } else if domain.trim().is_empty() && !unchecked {
            Some(
                "Enter the server domain your organisation gave you, \
                 or turn on \u{201c}Don't check the server\u{201d}",
            )
        } else {
            None
        };
        if let Some(missing) = missing {
            self.open_sign_in(ssid, hidden, method, Some(missing.into()));
            return;
        }
        let sign_in = SignIn {
            method,
            identity: &identity,
            password: password.as_str(),
            domain: &domain,
            unchecked,
        };
        let hint = hidden.then_some(Security::Enterprise);
        self.join(ssid, Secret::Enterprise(sign_in), hidden, hint);
    }

    /// Joins a hidden network by name, asking for its secret first when it
    /// has one.
    fn confirm_hidden_network(&mut self, security: Security) {
        let ssid = self
            .take_form()
            .into_iter()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if ssid.is_empty() || ssid.len() > 32 {
            let error = if ssid.is_empty() {
                "Enter the network's name"
            } else {
                "Network names have at most 32 bytes"
            };
            self.open_hidden_network(security, Some(error.into()), ssid);
            return;
        }
        match security {
            Security::Open => self.join(ssid, Secret::None, true, Some(security)),
            Security::Enterprise => {
                self.open_sign_in(ssid, true, EapMethod::Peap, None);
            }
            _ => self.open_dialog(
                Dialog::WifiPassword {
                    ssid,
                    hidden: true,
                    hint: Some(security),
                    error: None,
                },
                Some(TextField::password()),
            ),
        }
    }

    /// Saves a plugin VPN's user name and password into its profile.
    fn confirm_vpn_sign_in(&mut self, path: String, id: String) {
        let mut texts = self.take_form().into_iter();
        let user = texts.next().unwrap_or_default().trim().to_owned();
        let password = SecretString::new(texts.next().unwrap_or_default());
        if password.as_str().is_empty() {
            self.open_vpn_sign_in(path, id, Some("Enter the password".into()));
            return;
        }
        self.status = self
            .hardware
            .sign_in_vpn(&path, &user, password.as_str())
            .err()
            .map(|e| e.to_string());
    }

    /// Configures the hotspot, or asks again when the name or password is
    /// unusable.
    fn confirm_hotspot(&mut self) {
        let mut texts = self.take_form().into_iter();
        let name = texts.next().unwrap_or_default().trim().to_owned();
        let password = SecretString::new(texts.next().unwrap_or_default());
        if let Err(error) = crystal_ui::dbus::nm::hotspot_settings(&name, password.as_str()) {
            self.open_hotspot(Some(error.to_string()), Some(name));
            return;
        }
        self.status = self
            .hardware
            .configure_hotspot(&name, password.as_str())
            .err()
            .map(|e| e.to_string());
    }

    /// Restarts into the installed system image.
    fn restart_for_update(&mut self) {
        match crystal_sys::power::perform(crystal_sys::power::SystemAction::Reboot) {
            // Reaped off the event loop (the restart usually ends
            // this process first).
            Ok(Some(mut child)) => {
                std::thread::spawn(move || child.wait());
            }
            Ok(None) => {}
            Err(error) => self.status = Some(format!("Could not restart: {error}")),
        }
    }

    /// Changes your own password once the new one is valid.
    fn confirm_own_password(&mut self) {
        let mut texts = self.take_form().into_iter();
        let (current, new, again) = (
            texts.next().unwrap_or_default(),
            texts.next().unwrap_or_default(),
            texts.next().unwrap_or_default(),
        );
        if let Err(error) = crate::accounts::validate_new_password(&new, &again) {
            self.open_own_password(Some(error.into()));
            return;
        }
        self.start_account_job(crate::accounts::Job::OwnPassword {
            current: SecretString::new(current),
            new: SecretString::new(new),
        });
    }

    /// Sets another account's password once the new one is valid.
    fn confirm_set_password(&mut self, user: String) {
        let mut texts = self.take_form().into_iter();
        let (new, again) = (
            texts.next().unwrap_or_default(),
            texts.next().unwrap_or_default(),
        );
        if let Err(error) = crate::accounts::validate_new_password(&new, &again) {
            self.open_set_password(user, Some(error.into()));
            return;
        }
        self.start_account_job(crate::accounts::Job::SetPassword {
            user,
            new: SecretString::new(new),
        });
    }

    /// Creates an account once its names are valid and free and its
    /// password is valid.
    fn confirm_add_user(&mut self, admin: bool) {
        let texts = self.take_form();
        let [full_name, user, password, again] =
            <[String; 4]>::try_from(texts).unwrap_or_else(|_| Default::default());
        let full_name = full_name.trim().to_owned();
        let user = if user.trim().is_empty() {
            crate::accounts::suggest_username(&full_name)
        } else {
            user.trim().to_owned()
        };
        let taken = self
            .hardware
            .accounts
            .as_ref()
            .and_then(|a| a.snapshot.as_ref())
            .is_some_and(|s| s.accounts.iter().any(|a| a.user == user));
        let check = crate::accounts::validate_full_name(&full_name)
            .and_then(|()| crate::accounts::validate_username(&user))
            .and(if taken {
                Err("That user name is taken")
            } else {
                Ok(())
            })
            .and_then(|()| crate::accounts::validate_new_password(&password, &again));
        if let Err(error) = check {
            self.open_add_user(admin, Some(error.into()), [full_name, user]);
            return;
        }
        self.start_account_job(crate::accounts::Job::Create {
            full_name,
            user,
            password: SecretString::new(password),
            admin,
        });
    }

    /// Changes the disk password once all three fields agree.
    fn confirm_disk_password(&mut self) {
        let texts = self.take_form();
        let [current, new, again] =
            <[String; 3]>::try_from(texts).unwrap_or_else(|_| Default::default());
        let error = if current.is_empty() {
            Some("Enter the current disk password")
        } else if new.is_empty() {
            Some("Enter a new disk password")
        } else if new != again {
            Some("The new disk passwords do not match")
        } else {
            None
        };
        if let Some(error) = error {
            self.open_disk_password(Some(error.into()));
            return;
        }
        let device = self
            .hardware
            .privacy
            .as_ref()
            .and_then(|p| p.snapshot.as_ref())
            .and_then(|s| s.luks_device())
            .map(std::path::Path::to_path_buf);
        if let (Some(privacy), Some(device)) = (&mut self.hardware.privacy, device) {
            privacy.start(crate::privacy::Job::DiskPassword {
                device,
                current: SecretString::new(current),
                new: SecretString::new(new),
            });
        }
    }

    /// Adds the printer at the typed address.
    fn confirm_add_printer(&mut self) {
        let address = self
            .take_form()
            .into_iter()
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if address.is_empty() {
            self.open_add_printer(Some("Choose a printer, or enter its address".into()));
            return;
        }
        let Some(uri) = printer_address(&address) else {
            self.open_add_printer(Some(
                "Enter an address such as 192.168.1.20 or ipp://printer.local/ipp/print".into(),
            ));
            return;
        };
        let host = uri
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split(['/', ':']).next())
            .unwrap_or("Printer")
            .to_owned();
        self.start_printing(crate::printing::Action::Add {
            name: crate::printing::queue_name(&host),
            uri,
            info: host,
        });
    }

    /// Saves a shortcut (`default` restores it, empty or `off` turns it off),
    /// asking once before taking a combination from other actions.
    fn confirm_edit_shortcut(
        &mut self,
        action: ShortcutAction,
        conflict_combo: Option<KeyCombo>,
        text: Option<String>,
    ) {
        let raw = text.unwrap_or_default();
        let trimmed = raw.trim();
        let _ = self.store.reload();
        let mut c = self.store.current().clone();
        if trimmed.eq_ignore_ascii_case("default") {
            c.shortcuts.remove(action.id());
            self.status = self.store.save(c).err().map(|e| e.to_string());
            return;
        }
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
            c.shortcuts.insert(action.id().into(), String::new());
            self.status = self.store.save(c).err().map(|e| e.to_string());
            return;
        }
        let Some(combo) = crystal_config::KeyCombo::parse(trimmed) else {
            self.open_dialog(
                Dialog::EditShortcut {
                    action,
                    conflict_combo: None,
                    conflict_names: None,
                    error: Some(
                        "Use Modifier+Key (e.g. Super+Shift+T), \"off\", or \"default\".".into(),
                    ),
                },
                Some(TextField::new(raw)),
            );
            return;
        };
        let conflicts = crystal_config::shortcut_conflicts(&c.shortcuts, action, combo);
        if !conflicts.is_empty() && conflict_combo != Some(combo) {
            let names = conflicts
                .iter()
                .map(|other| other.label())
                .collect::<Vec<_>>()
                .join(", ");
            self.open_dialog(
                Dialog::EditShortcut {
                    action,
                    conflict_combo: Some(combo),
                    conflict_names: Some(names),
                    error: None,
                },
                Some(TextField::new(combo.to_string())),
            );
            return;
        }
        for other in conflicts {
            c.shortcuts.insert(other.id().into(), String::new());
        }
        if combo == action.default_combo() {
            c.shortcuts.remove(action.id());
        } else {
            c.shortcuts.insert(action.id().into(), combo.to_string());
        }
        self.status = self.store.save(c).err().map(|e| e.to_string());
    }

    /// Chooses the wallpaper for a custom date or time rule once `parse`
    /// accepts the text; otherwise asks again with its error.
    fn confirm_schedule_rule<E: std::fmt::Display>(
        &mut self,
        text: Option<String>,
        parse: fn(&str) -> Result<(String, WallpaperWindow), E>,
        dialog: fn(Option<String>) -> Dialog,
    ) {
        let raw = text.unwrap_or_default();
        match parse(&raw) {
            Ok((name, when)) => self.open_chooser(ChooserTarget::NewRule { name, when }, None),
            Err(error) => {
                self.open_dialog(dialog(Some(error.to_string())), Some(TextField::new(raw)))
            }
        }
    }

    /// Saves a new window rule, or reopens the form with what is wrong.
    fn confirm_window_rule(&mut self) {
        let mut form = self.take_form().into_iter();
        let mut fields: [String; 5] = std::array::from_fn(|_| form.next().unwrap_or_default());
        // A reopened form shows the app ID and tag trimmed.
        for field in &mut fields[..2] {
            *field = field.trim().to_owned();
        }
        let rule = match window_rule(&fields) {
            Ok(rule) => rule,
            Err(error) => {
                self.open_window_rule_form(Some(error), fields);
                return;
            }
        };
        let _ = self.store.reload();
        let mut c = self.store.current().clone();
        if c.window_rules.len() < crystal_config::MAX_WINDOW_RULES {
            c.window_rules.push(rule);
            self.status = self.store.save(c).err().map(|e| e.to_string());
        }
    }
}

/// The window rule the form's app ID, tag, workspace, mode, and opacity
/// fields describe, or what is wrong with them.
fn window_rule(fields: &[String; 5]) -> Result<WindowRule, &'static str> {
    let [app_id, tag, ws_raw, mode_raw, opacity_raw] = fields;
    let workspace = if ws_raw.trim().is_empty() {
        None
    } else {
        match ws_raw.trim().parse::<u8>() {
            Ok(n) if (1..=9).contains(&n) => Some(n),
            _ => return Err("Workspace must be 1–9 or empty."),
        }
    };
    let opacity = if opacity_raw.trim().is_empty() {
        None
    } else {
        match opacity_raw.trim().parse::<u8>() {
            Ok(n) if (10..=100).contains(&n) => Some(n),
            _ => return Err("Opacity must be 10–100 or empty."),
        }
    };
    let mode_lower = mode_raw.trim().to_ascii_lowercase();
    let floating = match mode_lower.as_str() {
        "floating" | "float" => Some(true),
        "tiled" | "tile" => Some(false),
        _ => None,
    };
    let always_on_top =
        matches!(mode_lower.as_str(), "on-top" | "always-on-top" | "top").then_some(true);
    let pip = matches!(mode_lower.as_str(), "pip" | "picture-in-picture").then_some(true);
    let rule = WindowRule {
        app_id: app_id.trim().to_owned(),
        tag: tag.trim().to_owned(),
        workspace,
        size: None,
        position: None,
        floating,
        always_on_top,
        pip,
        opacity,
    };
    if rule.is_valid() {
        Ok(rule)
    } else {
        Err("Enter at least an App ID or a Tag.")
    }
}

#[cfg(test)]
mod tests {
    use super::window_rule;

    #[test]
    fn window_rule_forms_parse_or_explain() {
        let form = |fields: [&str; 5]| window_rule(&fields.map(str::to_owned));
        let rule = form([" firefox ", "", "3", "Float", "80"]).unwrap();
        assert_eq!(rule.app_id, "firefox");
        assert_eq!(
            (rule.workspace, rule.floating, rule.opacity),
            (Some(3), Some(true), Some(80))
        );
        assert_eq!(form(["", "pip", "", "pip", ""]).unwrap().pip, Some(true));
        assert_eq!(
            form(["a", "", "10", "", ""]).unwrap_err(),
            "Workspace must be 1–9 or empty."
        );
        assert_eq!(
            form(["a", "", "", "", "5"]).unwrap_err(),
            "Opacity must be 10–100 or empty."
        );
        assert_eq!(
            form(["", "", "", "tiled", ""]).unwrap_err(),
            "Enter at least an App ID or a Tag."
        );
    }
}
