//! Pages that administer the computer: Users & Accounts, Privacy &
//! Security, Printers & Scanners, and the power policy on Battery.
use crate::gui::{Msg, Refract};
use crate::pages::{Item, action, section, shown};
use crystal_ui::icon::IconName;
use crystal_ui::layout::Row;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::*;
use crystal_ui::widgets::{Avatar, Button, IconButton};

pub(crate) fn small(label: &str, msg: Msg) -> Item {
    Node::button(Button::new(label).ghost().on_click(msg)).height_px(28.0)
}

fn buttons(items: Vec<Item>) -> Item {
    Node::row(Row::new(items).with_gap(6.0))
}

impl Refract {
    fn avatar_node(&self, user: &str, name: &str, size: f32) -> Item {
        let thumbnail = self
            .hardware
            .accounts
            .as_ref()
            .and_then(|accounts| accounts.snapshot.as_ref())
            .and_then(|snapshot| snapshot.avatar(user))
            .cloned()
            .or_else(|| {
                let is_me = self
                    .hardware
                    .accounts
                    .as_ref()
                    .and_then(|accounts| accounts.snapshot.as_ref())
                    .and_then(|snapshot| snapshot.current())
                    .map_or(user == self.name, |me| me.user == user);
                is_me.then(|| self.avatar.image()).flatten()
            });
        Node::avatar(Avatar::new(name, size).with_image(thumbnail))
    }

    pub(crate) fn users_page(&self) -> Vec<Item> {
        let snapshot = self
            .hardware
            .accounts
            .as_ref()
            .and_then(|accounts| accounts.snapshot.as_ref());
        let me = snapshot.and_then(|snapshot| snapshot.current());
        let (user, name, role) = me.map_or(
            (self.name.as_str(), self.name.as_str(), "Local account"),
            |me| (me.user.as_str(), me.display_name(), me.role()),
        );
        let busy = self.hardware.accounts.as_ref().is_some_and(|a| a.busy());
        let mut content = vec![
            hero(self.avatar_node(user, name, 56.0), name, role),
            group(vec![
                action("Picture", "Change…", Msg::ChangeAvatar),
                action("Password", "Change…", Msg::ChangeOwnPassword),
                match snapshot.filter(|s| s.greeter) {
                    Some(snapshot) => {
                        let on = snapshot.autologin.as_deref() == Some(user);
                        row(
                            "Log in automatically",
                            self.switch("auto_login", on, Msg::SetAutoLogin(!on)),
                        )
                    }
                    None => shown("Log in automatically", "Needs Crystal's login manager"),
                },
            ]),
        ];
        if let Some(row) = self.fingerprint_row() {
            content.push(section(
                vec![row],
                "Use a fingerprint to log in, unlock the screen, and approve administrator prompts. Your password always works too.",
            ));
        }
        let mut others: Vec<Item> = snapshot
            .into_iter()
            .flat_map(|snapshot| snapshot.others())
            .map(|account| {
                let subtitle = format!("{} · {}", account.role(), account.user);
                let mut trailing = vec![small(
                    "Password…",
                    Msg::SetUserPassword(account.user.clone()),
                )];
                if snapshot.is_some_and(|s| s.admin_group.is_some()) {
                    trailing.push(small(
                        if account.admin {
                            "Make standard"
                        } else {
                            "Make admin"
                        },
                        Msg::SetUserAdmin(account.user.clone(), !account.admin),
                    ));
                }
                trailing.push(Node::icon_button(
                    IconButton::new(IconName::TrashCan, "Remove")
                        .with_size(28.0)
                        .on_click(Msg::RemoveUser(account.user.clone())),
                ));
                detail_row(
                    self.avatar_node(&account.user, account.display_name(), 28.0),
                    account.display_name(),
                    &subtitle,
                    trailing,
                    None,
                )
            })
            .collect();
        if snapshot.is_none() && self.hardware.accounts.is_some() {
            others.push(shown("Other users", "Reading…"));
        }
        others.push(row(
            "Other users",
            buttons(vec![Node::button(
                Button::new("Add user…")
                    .disabled(busy)
                    .on_click(Msg::AddUser),
            )]),
        ));
        content.push(section(
            others,
            "Adding, removing, and changing other accounts asks for an administrator password. A removed account's files stay in its home folder.",
        ));
        content
    }
}

impl Refract {
    /// Thunderbolt and USB4 devices boltd knows, or nothing without any.
    fn thunderbolt_section(&self) -> Option<Item> {
        let thunderbolt = self.hardware.thunderbolt.as_ref()?;
        let devices = thunderbolt.devices.as_ref()?;
        if devices.is_empty() {
            return None;
        }
        let busy = thunderbolt.busy();
        let rows = devices
            .iter()
            .map(|device| {
                let mut trailing = Vec::new();
                if device.waiting() {
                    trailing.push(
                        Node::button(
                            Button::new("Allow")
                                .primary()
                                .disabled(busy)
                                .on_click(Msg::AllowThunderbolt(device.uid.clone())),
                        )
                        .height_px(28.0),
                    );
                } else if device.stored {
                    trailing.push(small("Forget", Msg::ForgetThunderbolt(device.uid.clone())));
                }
                detail_row(
                    device_glyph(IconName::Bolt, device.status == "authorized"),
                    &device.title(),
                    device.state(),
                    trailing,
                    None,
                )
            })
            .collect();
        Some(section(
            rows,
            "Thunderbolt and USB4 devices can read the computer's memory, so each one waits for you before it works. An allowed device works whenever it is plugged in.",
        ))
    }

    /// The fingerprint reader's row, or nothing without a reader.
    fn fingerprint_row(&self) -> Option<Item> {
        let fingerprint = self.hardware.fingerprint.as_ref()?;
        let Some(reader) = fingerprint.reader.as_ref() else {
            return Some(shown("Fingerprint", "Looking for a reader…"));
        };
        let reader = reader.as_ref()?;
        if let Some(progress) = fingerprint.progress() {
            return Some(detail_row(
                device_glyph(IconName::ShieldHalved, true),
                &crate::fingerprint::finger_label(&progress.finger),
                &progress.text(),
                vec![small("Cancel", Msg::CancelEnroll)],
                None,
            ));
        }
        let mut trailing = Vec::new();
        if reader.next_finger().is_some() {
            trailing.push(small("Add finger…", Msg::EnrollFinger));
        }
        if !reader.enrolled.is_empty() {
            trailing.push(small("Remove all", Msg::RemoveFingerprints));
        }
        Some(detail_row(
            device_glyph(IconName::ShieldHalved, !reader.enrolled.is_empty()),
            "Fingerprint",
            &format!("{} · {}", reader.summary(), reader.name),
            trailing,
            None,
        ))
    }

    fn app_name(&self, app: &str) -> String {
        self.hardware
            .apps
            .iter()
            .find(|entry| entry.id == app)
            .map_or_else(
                || crate::privacy::app_label(app),
                |entry| entry.name.clone(),
            )
    }

    pub(crate) fn startup_page(&self) -> Vec<Item> {
        let mut rows = Vec::new();
        for entry in &self.startup_apps {
            let source = match entry.source {
                crystal_ui::autostart::AutostartSource::User => "User",
                crystal_ui::autostart::AutostartSource::System => "System",
            };
            let detail = if entry.comment.is_empty() {
                format!("{source} · {}", entry.exec)
            } else {
                format!("{source} · {}", entry.comment)
            };
            let key = format!("startup:{}", entry.id);
            rows.push(detail_row(
                device_glyph(IconName::Bolt, entry.enabled),
                &entry.name,
                &detail,
                vec![self.switch(
                    &key,
                    entry.enabled,
                    Msg::ToggleStartup(entry.id.clone(), !entry.enabled),
                )],
                None,
            ));
        }
        if rows.is_empty() {
            rows.push(shown("Startup apps", "No XDG autostart entries found"));
        }
        rows.push(action("Autostart list", "Refresh", Msg::RefreshStartup));
        vec![section(
            rows,
            "Applications in ~/.config/autostart and /etc/xdg/autostart run automatically when you sign in to Crystal.",
        )]
    }

    pub(crate) fn privacy_page(&self) -> Vec<Item> {
        use crate::privacy::Resource;
        let c = self.store.current();
        let p = |key, default| c.preference(key, default);
        let flag = |label, key, default: bool| {
            self.toggle_row(
                label,
                key,
                p(key, if default { "on" } else { "off" }) == "on",
            )
        };
        let snapshot = self
            .hardware
            .privacy
            .as_ref()
            .and_then(|privacy| privacy.snapshot.as_ref());
        let mut security = vec![
            self.choice(
                "Screen lock",
                "screen_lock",
                p("screen_lock", "After 5 minutes"),
                &[
                    "After 1 minute",
                    "After 5 minutes",
                    "After 15 minutes",
                    "Never",
                ],
            ),
            flag("Require password after sleep", "password_after_sleep", true),
            flag("Firewall", "firewall", true),
        ];
        match snapshot {
            None if self.hardware.privacy.is_some() => {
                security.push(shown("Disk encryption", "Checking…"));
            }
            None => security.push(shown("Disk encryption", "Unavailable on this system")),
            Some(snapshot) if snapshot.volumes.is_empty() => {
                security.push(shown("Disk encryption", "Unknown"));
            }
            Some(snapshot) => {
                for volume in &snapshot.volumes {
                    let label = match volume.mount.as_str() {
                        "/" => "Disk encryption".to_owned(),
                        "/home" => "Home folder".to_owned(),
                        _ => "Swap".to_owned(),
                    };
                    let state = volume
                        .encryption
                        .as_ref()
                        .map_or_else(|| "Off".to_owned(), |kind| format!("On · {kind}"));
                    security.push(shown(&label, state));
                }
                if snapshot.luks_device().is_some() {
                    security.push(action("Disk password", "Change…", Msg::ChangeDiskPassword));
                }
            }
        }
        let encryption_note = match snapshot {
            Some(snapshot)
                if snapshot
                    .volumes
                    .iter()
                    .any(|volume| volume.mount == "/" && volume.encryption.is_none()) =>
            {
                "Your disk is not encrypted. Encryption is chosen when the system is installed."
            }
            _ => "The disk password unlocks your encrypted disk when the computer starts.",
        };
        let mut content = vec![section(security, encryption_note)];
        if let Some(devices) = self.thunderbolt_section() {
            content.push(devices);
        }
        let records_error = snapshot.and_then(|s| s.records.as_ref().err());
        for resource in Resource::ALL {
            let mut rows = Vec::new();
            if resource == Resource::Location {
                rows.push(flag("Location services", "location", false));
            }
            let mut any = false;
            for record in snapshot.into_iter().flat_map(|s| s.records(resource)) {
                any = true;
                let key = format!("perm:{}:{}", resource.label(), record.app);
                rows.push(detail_row(
                    device_glyph(
                        match resource {
                            Resource::Camera => IconName::Camera,
                            Resource::Microphone => IconName::Microphone,
                            Resource::Location => IconName::LocationDot,
                            Resource::Background => IconName::Bolt,
                            Resource::Notifications => IconName::Bell,
                            Resource::ScreenCast => IconName::Display,
                            Resource::Wallpaper => IconName::Image,
                        },
                        record.allowed,
                    ),
                    &self.app_name(&record.app),
                    if record.allowed { "Allowed" } else { "Denied" },
                    vec![
                        small("Forget", Msg::ForgetPermission(record.clone())),
                        self.switch(
                            &key,
                            record.allowed,
                            Msg::SetPermission(record.clone(), !record.allowed),
                        ),
                    ],
                    None,
                ));
            }
            if !any {
                rows.push(shown(
                    resource.label(),
                    if snapshot.is_some() {
                        "No apps have asked"
                    } else {
                        "Checking…"
                    },
                ));
            }
            let note = match resource {
                Resource::Location => "Apps must ask before using your location.",
                Resource::Camera => "Apps must ask before using the camera.",
                Resource::Microphone => {
                    "Apps must ask before using the microphone. Forget an answer to be asked again."
                }
                Resource::Background => "Apps running in the background or at login.",
                Resource::Notifications => "Portal notification permissions for sandboxed apps.",
                Resource::ScreenCast => "Apps allowed to share your screen.",
                Resource::Wallpaper => "Apps allowed to change your wallpaper.",
            };
            content.push(section(rows, note));
        }
        let search = match p("desktop_search", "names") {
            "off" => "Off",
            "contents" => "Names and contents",
            _ => "File names",
        };
        content.push(section(
            vec![self.choices(
                "Search files in Start",
                "desktop_search",
                search,
                [
                    ("names", "File names"),
                    ("contents", "Names and contents"),
                    ("off", "Off"),
                ]
                .into_iter(),
            )],
            "The index stays on this computer, in your cache folder. It is refreshed only when you open Start, at most every 30 minutes. Contents covers small text files.",
        ));
        if let Some(error) = records_error {
            content.push(group(vec![footnote(error)]));
        }
        content.push(section(
            vec![flag("Share diagnostics", "diagnostics", false)],
            "Crystal currently sends no diagnostics.",
        ));
        content
    }
}

impl Refract {
    pub(crate) fn printers_page(&self) -> Vec<Item> {
        use crate::printing::{Action, PrinterState};
        let printing = self.hardware.printing.as_ref();
        let snapshot = printing.and_then(|printing| printing.snapshot.as_ref());
        let busy = printing.is_some_and(|printing| printing.busy());
        let mut printers = Vec::new();
        match snapshot.map(|snapshot| &snapshot.printers) {
            None => printers.push(shown(
                "Printers",
                if printing.is_some() {
                    "Reading…"
                } else {
                    "Unavailable on this system"
                },
            )),
            Some(Err(error)) => printers.push(footnote(error)),
            Some(Ok(list)) => {
                if list.is_empty() {
                    printers.push(shown("Printers", "None set up"));
                }
                for printer in list {
                    let mut trailing = Vec::new();
                    if !printer.default {
                        trailing.push(small(
                            "Make default",
                            Msg::Printing(Action::SetDefault(printer.name.clone())),
                        ));
                    }
                    trailing.push(small(
                        "Test page",
                        Msg::Printing(Action::TestPage(printer.name.clone())),
                    ));
                    trailing.push(small(
                        if printer.state == PrinterState::Stopped {
                            "Resume"
                        } else {
                            "Pause"
                        },
                        Msg::Printing(if printer.state == PrinterState::Stopped {
                            Action::Resume(printer.name.clone())
                        } else {
                            Action::Pause(printer.name.clone())
                        }),
                    ));
                    trailing.push(Node::icon_button(
                        IconButton::new(IconName::TrashCan, "Remove")
                            .with_size(28.0)
                            .on_click(Msg::Printing(Action::Remove(printer.name.clone()))),
                    ));
                    printers.push(detail_row(
                        device_glyph(IconName::Print, printer.state == PrinterState::Printing),
                        printer.label(),
                        &printer.summary(),
                        trailing,
                        None,
                    ));
                }
            }
        }
        if snapshot.is_some_and(|snapshot| snapshot.printers.is_ok()) {
            printers.push(row(
                "",
                buttons(vec![
                    Node::button(Button::new("Refresh").on_click(Msg::RefreshPrinters)),
                    Node::button(
                        Button::new("Add printer…")
                            .disabled(busy)
                            .on_click(Msg::AddPrinter),
                    ),
                ]),
            ));
        }
        let mut content = vec![section(
            printers,
            "New printers use driverless printing (IPP Everywhere), which works with most printers made since 2010. Changing printers may ask for an administrator password.",
        )];
        if let Some(snapshot) = snapshot.filter(|snapshot| snapshot.printers.is_ok()) {
            let mut jobs: Vec<Item> = snapshot
                .jobs
                .iter()
                .map(|job| {
                    detail_row(
                        device_glyph(IconName::FileLines, job.state == "Printing"),
                        if job.name.is_empty() {
                            "Untitled"
                        } else {
                            &job.name
                        },
                        &format!("{} · {}", job.state, job.printer),
                        vec![small("Cancel", Msg::Printing(Action::Cancel(job.id)))],
                        None,
                    )
                })
                .collect();
            if jobs.is_empty() {
                jobs.push(shown("Print queue", "Empty"));
            }
            content.push(section(jobs, "Documents waiting to print."));
        }
        let mut scanners = Vec::new();
        match snapshot.map(|snapshot| &snapshot.scanners) {
            None => scanners.push(shown("Scanners", "Looking…")),
            Some(Err(error)) => scanners.push(footnote(error)),
            Some(Ok(list)) if list.is_empty() => scanners.push(shown("Scanners", "None found")),
            Some(Ok(list)) => {
                for scanner in list {
                    scanners.push(detail_row(
                        device_glyph(IconName::Image, false),
                        &scanner.label,
                        &scanner.device,
                        vec![small(
                            "Scan",
                            Msg::Printing(Action::Scan(scanner.device.clone())),
                        )],
                        None,
                    ));
                }
            }
        }
        content.push(section(
            scanners,
            "Scans are saved as PNG images in your Pictures folder.",
        ));
        content
    }
}

impl Refract {
    /// Power mode and lid policy rows for the Battery page.
    pub(crate) fn power_policy(&self) -> Vec<Item> {
        use crate::power::{HIBERNATE_DELAYS, Job, LidAction};
        use crystal_ui::dbus::power_profiles::label;
        let Some(snapshot) = self
            .hardware
            .power
            .as_ref()
            .and_then(|p| p.snapshot.as_ref())
        else {
            return Vec::new();
        };
        let mut content = Vec::new();
        if let Some(modes) = &snapshot.modes
            && !modes.available.is_empty()
        {
            let labels: Vec<(String, String)> = modes
                .available
                .iter()
                .map(|profile| (profile.clone(), label(profile)))
                .collect();
            let field = self.picker(
                "Power mode",
                "power_mode",
                &label(&modes.active),
                labels.iter().map(|(id, text)| {
                    (
                        text.as_str(),
                        Msg::Power(Job::Mode(modes.clone(), id.clone())),
                    )
                }),
            );
            content.push(section(
                vec![field],
                "Power saver switches this to its saving mode and back.",
            ));
        }
        if let Some(policy) = &snapshot.policy {
            let lid = |title: &str, key: &'static str, current: LidAction, battery: bool| {
                self.picker(
                    title,
                    key,
                    current.label(),
                    policy.choices().map(|action| {
                        let (battery_action, plugged) = if battery {
                            (action, policy.lid_plugged)
                        } else {
                            (policy.lid_battery, action)
                        };
                        (
                            action.label(),
                            Msg::Power(Job::Lid {
                                battery: battery_action,
                                plugged,
                            }),
                        )
                    }),
                )
            };
            let mut rows = vec![
                lid(
                    "Lid closed on battery",
                    "lid_battery",
                    policy.lid_battery,
                    true,
                ),
                lid(
                    "Lid closed when plugged in",
                    "lid_plugged",
                    policy.lid_plugged,
                    false,
                ),
            ];
            if policy.uses_suspend_then_hibernate() {
                let current = policy
                    .hibernate_delay
                    .as_deref()
                    .and_then(|id| HIBERNATE_DELAYS.iter().find(|(d, _)| *d == id))
                    .map_or("System default", |(_, text)| text);
                rows.push(
                    self.picker(
                        "Hibernate after",
                        "hibernate_delay",
                        current,
                        HIBERNATE_DELAYS.iter().map(|(id, text)| {
                            (*text, Msg::Power(Job::HibernateDelay((*id).into())))
                        }),
                    ),
                );
            }
            content.push(section(
                rows,
                "Sleep, then hibernate saves the session to disk after a while asleep, so a forgotten laptop uses no battery. Changing these asks for an administrator password.",
            ));
        }
        content
    }
}

impl Refract {
    /// Default Apps rows for files Crystal opens with other apps.
    pub(crate) fn viewer_defaults(&self) -> Vec<Item> {
        use crate::defaults::ROLES;
        let defaults = self.hardware.defaults.as_ref();
        let Some(snapshot) = defaults.and_then(|d| d.snapshot.as_ref()) else {
            return vec![group(vec![shown(
                "Viewers and players",
                if defaults.is_some() {
                    "Reading…"
                } else {
                    "Unavailable"
                },
            )])];
        };
        let installing = defaults.and_then(|d| d.installing);
        let mut rows = Vec::new();
        for (index, role) in ROLES.iter().enumerate() {
            let (_, recommended) = role.recommended;
            let get = || {
                Node::button(
                    Button::new(if installing == Some(index) {
                        "Installing…".to_owned()
                    } else {
                        format!("Get {recommended}")
                    })
                    .disabled(installing.is_some())
                    .on_click(Msg::InstallApp(index)),
                )
            };
            if role.mime_types.is_empty() {
                rows.push(if snapshot.has_recommended(role) {
                    shown(role.label, recommended)
                } else {
                    row(role.label, get())
                });
                continue;
            }
            let handlers: Vec<_> = snapshot.handlers_for(role).collect();
            if handlers.is_empty() {
                rows.push(row(role.label, get()));
                continue;
            }
            let current = snapshot
                .current(role)
                .map_or("Choose app…", |handler| handler.name.as_str());
            rows.push(self.picker(
                role.label,
                role.key,
                current,
                handlers.into_iter().map(|handler| {
                    (
                        handler.name.as_str(),
                        Msg::SetDefaultApp(index, handler.id.clone()),
                    )
                }),
            ));
        }
        vec![section(
            rows,
            "Crystal recommends these apps from Flathub for jobs it leaves to other apps. They use nothing until opened, and Software Update keeps them current.",
        )]
    }
}
