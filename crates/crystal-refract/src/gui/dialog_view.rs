//! The open dialog: its title, message, icon, and confirm button, and the
//! form rows and choices below its field.
use super::{Dialog, FORM_POINTER, HIDDEN_SECURITY, MAX_FORM_FIELDS, Msg, Refract, choice_row};
use crate::updates::{FlatpakScope, PackageSource};
use crystal_ui::ViewCx;
use crystal_ui::dbus::nm::EapMethod;
use crystal_ui::icon::IconName;
use crystal_ui::text::TextStyle;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::row;
use crystal_ui::widgets::{Button, Label, Prompt, prompt_field};

/// A dialog's title, message, icon, and confirm button label (none when
/// only Cancel applies).
type DialogText = (String, Option<String>, IconName, Option<&'static str>);

impl Refract {
    pub(super) fn dialog_view(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        let dialog = self.dialog.as_ref()?;
        let (title, message, icon, confirm) = self.dialog_text(dialog)?;
        Some(
            Prompt {
                title,
                message,
                icon: Some(icon),
                field: self.field.as_ref().map(|field| field.node_with(Msg::Field)),
                confirm: confirm.map(|label| (label.to_owned(), Msg::Confirm)),
                cancel: ("Cancel".to_owned(), Msg::Cancel),
                inside: Msg::FieldFocus,
            }
            .view_with(
                cx.viewport(),
                cx.breakpoint(),
                self.dialog_motion.value(self.anim_now),
                self.dialog_extra(dialog),
            ),
        )
    }

    /// What `dialog` says; none while a pairing dialog has no request.
    fn dialog_text(&self, dialog: &Dialog) -> Option<DialogText> {
        self.network_dialog_text(dialog)
            .or_else(|| self.system_dialog_text(dialog))
            .or_else(|| account_dialog_text(dialog))
            .or_else(|| personal_dialog_text(dialog))
    }

    /// Wi-Fi, Bluetooth, VPN, hotspot, and proxy dialogs.
    fn network_dialog_text(&self, dialog: &Dialog) -> Option<DialogText> {
        match dialog {
            Dialog::WifiPassword { ssid, error, .. } => Some((
                format!("Join “{ssid}”"),
                Some(
                    error
                        .clone()
                        .unwrap_or_else(|| "Enter the network's password.".into()),
                ),
                IconName::Lock,
                Some("Join"),
            )),
            Dialog::WifiSignIn {
                ssid,
                error,
                unchecked,
                ..
            } => Some((
                format!("Sign in to “{ssid}”"),
                Some(error.clone().unwrap_or_else(|| {
                    if *unchecked {
                        "The server is not checked: a nearby access point with this \
                         name could pose as it and capture your sign-in."
                            .into()
                    } else {
                        "This network asks for the account your organisation gave you.".into()
                    }
                })),
                IconName::Lock,
                Some("Join"),
            )),
            Dialog::HiddenNetwork { error, .. } => Some((
                "Other network".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Enter the name of a network that does not broadcast it.".into()
                })),
                IconName::Wifi,
                Some("Next"),
            )),
            Dialog::Forget(ssid) => Some((
                format!("Forget “{ssid}”?"),
                Some("Crystal will no longer join this network by itself, and its password is deleted.".into()),
                IconName::Wifi,
                Some("Forget"),
            )),
            Dialog::RemoveDevice(path) => Some({
                let name = self
                    .hardware
                    .bluetooth
                    .as_ref()
                    .and_then(|bluetooth| bluetooth.device(path))
                    .map_or("this device", |device| device.label());
                (
                    format!("Remove {name}?"),
                    Some("It is unpaired. Pair it again to use it.".into()),
                    IconName::Bluetooth,
                    Some("Remove"),
                )
            }),
            Dialog::Pairing => self.pairing_text(),
            Dialog::RemoveVpn { id, .. } => Some((
                format!("Remove “{id}”?"),
                Some("Its settings and saved password are deleted. Import the file again to use it.".into()),
                IconName::ShieldHalved,
                Some("Remove"),
            )),
            Dialog::VpnSignIn { id, error, .. } => Some((
                format!("Sign in to “{id}”"),
                Some(error.clone().map_or_else(
                    || "Enter the account your VPN provider gave you.".into(),
                    |error| format!("{error}. Enter the account your VPN provider gave you."),
                )),
                IconName::ShieldHalved,
                Some("Connect"),
            )),
            Dialog::Hotspot { error } => Some((
                "Hotspot".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Phones join with this name and password, or by scanning the code.".into()
                })),
                IconName::ShareNodes,
                Some("Save"),
            )),
            Dialog::Proxy { key, error } => Some({
                let (title, hint) = match *key {
                    "proxy_http" => ("Web proxy", "Host and port, such as proxy.example.org:3128. Leave empty for none."),
                    "proxy_https" => ("Secure web proxy", "Host and port. Leave empty to use the web proxy."),
                    "proxy_socks" => ("SOCKS proxy", "Host and port of a SOCKS5 proxy, such as 127.0.0.1:1080."),
                    "proxy_ignore" => ("Bypass the proxy for", "Hosts and networks, separated by commas, such as localhost, .example.org, 10.0.0.0/8."),
                    _ => ("Configuration URL", "The address of a PAC file. Leave empty to find one on the network (WPAD)."),
                };
                (
                    title.into(),
                    Some(error.clone().unwrap_or_else(|| hint.into())),
                    IconName::Globe,
                    Some("Save"),
                )
            }),
            _ => None,
        }
    }

    /// The question BlueZ's pairing agent asks.
    fn pairing_text(&self) -> Option<DialogText> {
        use crystal_ui::dbus::bluez::AgentRequest;
        let request = self
            .hardware
            .bluetooth
            .as_ref()
            .and_then(|bluetooth| bluetooth.prompt.as_ref())
            .map(|prompt| prompt.request.clone())?;
        let device = request.device().to_owned();
        match request {
            AgentRequest::Confirm { passkey, .. } => Some((
                format!("Pair with {device}?"),
                Some(format!("Check that {device} shows {passkey:06}.")),
                IconName::Bluetooth,
                Some("Pair"),
            )),
            AgentRequest::Authorize { .. } => Some((
                format!("Pair with {device}?"),
                None,
                IconName::Bluetooth,
                Some("Pair"),
            )),
            AgentRequest::Service { .. } => Some((
                format!("Allow {device} to connect?"),
                Some("It is paired but not trusted.".into()),
                IconName::Bluetooth,
                Some("Allow"),
            )),
            AgentRequest::PinCode { .. } => Some((
                format!("Pair with {device}"),
                Some("Enter the PIN shown on the device or in its manual (often 0000).".into()),
                IconName::Bluetooth,
                Some("Pair"),
            )),
            AgentRequest::Passkey { .. } => Some((
                format!("Pair with {device}"),
                Some("Enter the six-digit code shown on the device.".into()),
                IconName::Bluetooth,
                Some("Pair"),
            )),
            AgentRequest::Display { code, .. } => Some((
                format!("Pair with {device}"),
                Some(format!("Type {code} on {device}, then press Enter on it.")),
                IconName::Bluetooth,
                None,
            )),
        }
    }

    /// Storage, update, printer, and disk password dialogs.
    fn system_dialog_text(&self, dialog: &Dialog) -> Option<DialogText> {
        match dialog {
            Dialog::EmptyTrash { items, bytes } => Some((
                "Empty the Trash?".into(),
                Some(format!(
                    "Permanently delete {items} {} ({})? This cannot be undone.",
                    if *items == 1 { "item" } else { "items" },
                    crate::storage::format_bytes(*bytes)
                )),
                IconName::TrashCan,
                Some("Empty"),
            )),
            Dialog::CleanTemp { bytes } => Some((
                "Clean temporary files?".into(),
                Some(format!(
                    "Remove {} of cached files from your user cache? Apps will rebuild caches they need.",
                    crate::storage::format_bytes(*bytes)
                )),
                IconName::HardDrive,
                Some("Clean"),
            )),
            Dialog::RunUpdates { count, image } => Some((
                if *count == 0 {
                    "Update the system?".to_owned()
                } else {
                    format!(
                        "Install {count} {}?",
                        if *count == 1 { "update" } else { "updates" }
                    )
                },
                Some(if *image {
                    "A new system image is built and installed; it starts at the next restart. An administrator approves it."
                        .into()
                } else {
                    "System updates ask for an administrator before they install.".into()
                }),
                IconName::ArrowsRotate,
                Some("Update"),
            )),
            Dialog::RestartForUpdate => Some((
                "Restart now?".to_owned(),
                Some("Save your work first: open apps close.".into()),
                IconName::ArrowsRotate,
                Some("Restart"),
            )),
            Dialog::UninstallPackage {
                name,
                source,
                scope,
                ..
            } => Some((
                format!("Uninstall “{name}”?"),
                Some(if *source == PackageSource::Flatpak {
                    match scope {
                        Some(FlatpakScope::System) => "Remove this app for every account, with the runtimes only it used? Its settings and files stay.".into(),
                        _ => "Remove this app, with the runtimes only it used? Its settings and files stay.".into(),
                    }
                } else {
                    "Remove this package and its unused dependencies? An administrator approves it."
                        .into()
                }),
                IconName::TrashCan,
                Some("Uninstall"),
            )),
            Dialog::AddPrinter { error } => Some({
                let searching = self.hardware.printing.as_ref().is_some_and(|p| p.searching);
                (
                    "Add a printer".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        if searching {
                            "Looking for printers on the network and USB…".into()
                        } else {
                            "Choose a printer below, or enter its network address.".into()
                        }
                    })),
                    IconName::Print,
                    Some("Add"),
                )
            }),
            Dialog::DiskPassword { error } => Some((
                "Change the disk password".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Keep the new password safe: without it the disk cannot be unlocked.".into()
                })),
                IconName::HardDrive,
                Some("Change"),
            )),
            _ => None,
        }
    }

    /// A button per printer the search found (at most six), or a note that
    /// it found none.
    fn push_found_printers(&self, extra: &mut Vec<Node<Msg>>) {
        let devices = self
            .hardware
            .printing
            .as_ref()
            .and_then(|p| p.devices.as_ref());
        for device in devices.into_iter().flatten().take(6) {
            let label = if device.info.is_empty() {
                &device.model
            } else {
                &device.info
            };
            extra.push(
                Node::button(Button::new(label.as_str()).on_click(Msg::Printing(
                    crate::printing::Action::Add {
                        name: device.queue_name(),
                        uri: device.uri.clone(),
                        info: label.clone(),
                    },
                )))
                .fill_width(),
            );
        }
        if devices.is_some_and(Vec::is_empty) {
            extra.push(Node::label(
                Label::new("No printers were found.")
                    .secondary()
                    .with_style(TextStyle::small()),
            ));
        }
    }

    /// The form fields, then the choices and switches `dialog` adds.
    fn dialog_extra(&self, dialog: &Dialog) -> Vec<Node<Msg>> {
        let mut extra: Vec<Node<Msg>> = self
            .form
            .iter()
            .take(MAX_FORM_FIELDS)
            .enumerate()
            .map(|(index, (label, field))| {
                prompt_field(
                    label,
                    field.node_with(FORM_POINTER[index]),
                    index == self.form_focus,
                )
            })
            .collect();
        match dialog {
            Dialog::HiddenNetwork { security, .. } => {
                extra.push(choice_row(
                    "Security",
                    HIDDEN_SECURITY
                        .iter()
                        .enumerate()
                        .map(|(i, (option, label))| (*label, *option == *security, i)),
                ));
            }
            Dialog::AddPrinter { .. } => self.push_found_printers(&mut extra),
            Dialog::WifiSignIn {
                method, unchecked, ..
            } => {
                extra.push(choice_row(
                    "Method",
                    EapMethod::ALL
                        .iter()
                        .enumerate()
                        .map(|(i, option)| (option.label(), option == method, i)),
                ));
                extra.push(row(
                    "Don't check the server",
                    self.switch("form_unchecked", *unchecked, Msg::FormSwitch),
                ));
            }
            _ => {}
        }
        if let Dialog::AddUser { admin, .. } = dialog {
            extra.push(row(
                "Administrator",
                self.switch("form_admin", *admin, Msg::FormSwitch),
            ));
        }
        extra
    }
}

/// Account dialogs.
fn account_dialog_text(dialog: &Dialog) -> Option<DialogText> {
    match dialog {
        Dialog::OwnPassword { error } => Some((
            "Change your password".into(),
            error.clone(),
            IconName::Lock,
            Some("Change"),
        )),
        Dialog::SetPassword { user, error } => Some((
            format!("New password for {user}"),
            Some(
                error
                    .clone()
                    .unwrap_or_else(|| "They use it the next time they log in.".into()),
            ),
            IconName::Lock,
            Some("Set"),
        )),
        Dialog::AddUser { error, .. } => Some((
            "Add a user".into(),
            error.clone(),
            IconName::UserGroup,
            Some("Add"),
        )),
        Dialog::RemoveUser(user) => Some((
            format!("Remove {user}?"),
            Some("They can no longer log in. Their home folder and files are kept.".into()),
            IconName::UserGroup,
            Some("Remove"),
        )),
        _ => None,
    }
}

/// Wallpaper schedule, window rule, and shortcut dialogs.
fn personal_dialog_text(dialog: &Dialog) -> Option<DialogText> {
    match dialog {
            Dialog::AddDateRule { error } => Some((
                "Custom date range".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Enter Name, MM-DD to MM-DD (e.g. Holiday, 12-01 to 12-26) or a single date (07-04).".into()
                })),
                IconName::Star,
                Some("Choose Wallpaper…"),
            )),
            Dialog::AddTimeRule { error } => Some((
                "Custom time of day".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Enter Name, HH:MM to HH:MM in 24-hour time (e.g. Night, 20:00 to 06:00).".into()
                })),
                IconName::Clock,
                Some("Choose Wallpaper…"),
            )),
            Dialog::AddWindowRule { error } => Some((
                "Add window rule".into(),
                Some(error.clone().unwrap_or_else(|| {
                    "Match an app ID (e.g. crystal.onyx) and/or xdg_toplevel_tag_v1 tag.".into()
                })),
                IconName::Display,
                Some("Add rule"),
            )),
            Dialog::EditShortcut {
                action,
                conflict_names,
                error,
                ..
            } => Some((
                action.label().into(),
                Some(if let Some(names) = conflict_names {
                    format!(
                        "Conflict: already assigned to {names}. Confirm again to replace it."
                    )
                } else if let Some(err) = error {
                    err.clone()
                } else {
                    format!(
                        "Default: {}. Enter Modifier+Key (e.g. Super+Shift+T), \"off\", or \"default\".",
                        action.default_combo()
                    )
                }),
                IconName::Keyboard,
                Some(if conflict_names.is_some() {
                    "Replace"
                } else {
                    "Save"
                }),
            )),
            _ => None,
        }
}
