//! Taskbar pins and the taskbar layout.

use super::*;

impl Shell {
    pub fn taskbar_windows(&self, key: &str) -> Vec<&Window> {
        self.windows
            .iter()
            .filter(|window| taskbar::window_key_for(self, window) == key)
            .collect()
    }

    /// Moves the pinned `key` to `slot` among the taskbar's shown pins.
    pub(crate) fn move_taskbar_pin(&mut self, key: &str, slot: usize) {
        self.reload_before_save();
        let mut config = self.config.current().clone();
        let Some(pins) = taskbar::move_pin(self, &config.taskbar_pins, key, slot) else {
            return;
        };
        config.taskbar_pins = pins;
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save taskbar pins: {error}");
        }
    }

    /// Pins `key` to the taskbar, or unpins it.
    pub(crate) fn toggle_taskbar_pin(&mut self, key: &str, cx: &mut UpdateCx) {
        self.reload_before_save();
        let mut config = self.config.current().clone();
        let pinned = if let Some(index) = config.taskbar_pins.iter().position(|pin| pin == key) {
            config.taskbar_pins.remove(index);
            false
        } else if config.taskbar_pins.len() < crystal_config::MAX_TASKBAR_PINS {
            config.taskbar_pins.push(key.to_owned());
            true
        } else {
            return;
        };
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save taskbar pins: {error}");
        }
        if pinned {
            // Capture any logo already known for this app (including a running
            // window's xdg_toplevel_icon_v1) and persist it for non-desktop pins.
            let existing = self
                .logos
                .get(key)
                .and_then(|logo| logo.as_ref())
                .cloned()
                .or_else(|| {
                    self.windows
                        .iter()
                        .find(|w| taskbar::window_key_for(self, w) == key)
                        .and_then(|w| self.window_icons.get(&w.id()).cloned())
                });
            if let Some(logo) = existing {
                if !self.deterministic {
                    crystal_ui::appicon::save_cached_pin_logo(key, &logo);
                }
                self.logos.insert(key.to_owned(), Some(logo));
            } else {
                self.load_logo_for_key(key, None, None);
            }
        } else if !self.deterministic
            && (!taskbar::is_program(key) || !std::path::Path::new(key).exists())
        {
            crystal_ui::appicon::remove_cached_pin_logo(key);
        }
        self.invalidate_chrome(cx);
    }

    pub(crate) fn taskbar_click(&mut self, key: &str, cx: &mut UpdateCx) {
        let windows: Vec<Window> = self.taskbar_windows(key).into_iter().cloned().collect();
        if self.compact() {
            self.close_all(cx);
            match windows.last() {
                Some(window) => cx.shell_request(
                    protocol::SHELL_REQ_ACTIVATE,
                    window_args(window.client, window.surface),
                ),
                None => self.launch_id(key, &[]),
            }
            return;
        }
        let here: Vec<&Window> = windows
            .iter()
            .filter(|window| window.workspace == self.workspace)
            .collect();
        if here.is_empty() {
            match windows.last() {
                Some(window) => {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(window.workspace)],
                    );
                    cx.shell_request(
                        protocol::SHELL_REQ_ACTIVATE,
                        window_args(window.client, window.surface),
                    );
                }
                None => self.launch_id(key, &[]),
            }
            return;
        }
        let focused = here
            .iter()
            .position(|window| window.id() == self.focus && !window.minimized);
        let (opcode, target) = match focused {
            Some(index) if here.len() > 1 => {
                (protocol::SHELL_REQ_ACTIVATE, here[(index + 1) % here.len()])
            }
            Some(index) => (protocol::SHELL_REQ_MINIMIZE, here[index]),
            None => (protocol::SHELL_REQ_ACTIVATE, here[here.len() - 1]),
        };
        cx.shell_request(opcode, window_args(target.client, target.surface));
    }

    pub(crate) fn close_app_windows(&mut self, key: &str, cx: &mut UpdateCx) {
        let targets: Vec<(u64, u32)> = self
            .taskbar_windows(key)
            .into_iter()
            .map(Window::id)
            .collect();
        for (client, surface) in targets {
            cx.shell_request(protocol::SHELL_REQ_CLOSE, window_args(client, surface));
        }
    }

    /// Picks up changes another program made before the shell saves on
    /// top of them.
    pub(crate) fn reload_before_save(&mut self) {
        if let Err(error) = self.config.reload() {
            eprintln!("crystal-shell: cannot reload the configuration: {error}");
        }
    }

    pub(crate) fn persist_layout(&mut self, mode: Layout) {
        let layout = mode.name();
        if self
            .config
            .current()
            .preference("window_layout", Layout::Tiling.name())
            == layout
        {
            return;
        }
        self.reload_before_save();
        let mut config = self.config.current().clone();
        config
            .preferences
            .insert("window_layout".into(), layout.into());
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save window layout: {error}");
        }
    }

    pub(crate) fn set_layout(&mut self, mode: Layout, cx: &mut UpdateCx) {
        if self.compact() {
            return;
        }
        self.layout = mode;
        self.persist_layout(mode);
        cx.shell_request(
            protocol::SHELL_REQ_SET_LAYOUT_MODE,
            vec![WireArg::Uint(mode.wire())],
        );
    }
}
