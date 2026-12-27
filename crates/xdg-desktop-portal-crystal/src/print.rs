//! `org.freedesktop.impl.portal.Print`: the print dialog, the settings it
//! hands back to the frontend, and the job sent to CUPS.
//!
//! `PreparePrint` shows the dialog and answers GTK-style settings plus a
//! token; `Print` with that token sends the app's document to CUPS without
//! asking again (or shows the dialog first when the app skipped
//! `PreparePrint`). CUPS is reached over IPP (`crystal_ui::ipp`) on a
//! short-lived worker; the document streams through one small buffer, so
//! its content never matters (pipe, memfd, or a file inside the sandbox).

use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::Value;
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Size;
use crystal_ui::icon::IconName;
use crystal_ui::ipp::{self, JobOptions, Printer};
use crystal_ui::layout::{Align, Column, Justify, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, Label, settings};
use std::io::{self, Read};
use std::time::{Duration, Instant};

/// Printers listed in the dialog; CUPS may know more.
const MAX_LISTED: usize = 8;
const MAX_COPIES: u32 = 99;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paper {
    A4,
    Letter,
}

impl Paper {
    /// GTK's paper name, size in millimetres, and the IPP media name.
    fn spec(self) -> (&'static str, &'static str, f64, f64, &'static str) {
        match self {
            Self::A4 => ("iso_a4", "A4", 210.0, 297.0, "iso_a4_210x297mm"),
            Self::Letter => ("na_letter", "US Letter", 215.9, 279.4, "na_letter_8.5x11in"),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "iso_a4" | "a4" | "A4" => Some(Self::A4),
            "na_letter" | "letter" | "Letter" => Some(Self::Letter),
            _ => None,
        }
    }

    /// Letter where the locale's country uses it, else A4.
    fn for_locale() -> Self {
        let locale = ["LC_ALL", "LC_PAPER", "LANG"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        let country = locale
            .split(['.', '@'])
            .next()
            .and_then(|tag| tag.split('_').nth(1))
            .unwrap_or_default();
        if matches!(
            country,
            "US" | "CA" | "MX" | "PH" | "CL" | "CO" | "CR" | "GT" | "PA" | "PR" | "SV" | "VE"
        ) {
            Self::Letter
        } else {
            Self::A4
        }
    }
}

/// What the dialog chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintSettings {
    pub printer: String,
    pub copies: u32,
    pub landscape: bool,
    pub paper: Paper,
    pub two_sided: bool,
    /// 0-based inclusive page ranges (GTK's form); empty for every page.
    pub page_ranges: Vec<(i32, i32)>,
}

fn text<'a>(dict: Option<&'a Value>, key: &str) -> &'a str {
    dict.and_then(|dict| dict.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Parses GTK's `page-ranges` ("0-2,4"); bounded.
pub fn parse_page_ranges(text: &str) -> Vec<(i32, i32)> {
    text.split(',')
        .filter_map(|part| {
            let part = part.trim();
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let first: i32 = first.trim().parse().ok()?;
            let last: i32 = last.trim().parse().ok()?;
            (first >= 0 && last >= first).then_some((first, last))
        })
        .take(32)
        .collect()
}

/// Zero-based page ranges as the user counts them: "1–3, 5".
pub fn pages_label(ranges: &[(i32, i32)]) -> String {
    let mut label = String::new();
    for (index, &(first, last)) in ranges.iter().enumerate() {
        if index > 0 {
            label.push_str(", ");
        }
        if first == last {
            label.push_str(&(first + 1).to_string());
        } else {
            label.push_str(&format!("{}–{}", first + 1, last + 1));
        }
    }
    label
}

impl PrintSettings {
    /// The app's suggestions (`settings` and `page_setup` of the call).
    pub fn from_portal(settings: Option<&Value>, page_setup: Option<&Value>) -> Self {
        let copies = text(settings, "n-copies")
            .parse::<u32>()
            .unwrap_or(1)
            .clamp(1, MAX_COPIES);
        let orientation = match text(settings, "orientation") {
            "" => text(page_setup, "Orientation"),
            value => value,
        };
        let paper = Paper::from_name(text(page_setup, "Name"))
            .or_else(|| Paper::from_name(text(settings, "paper-format")))
            .unwrap_or_else(Paper::for_locale);
        let page_ranges = if text(settings, "print-pages") == "ranges" {
            parse_page_ranges(text(settings, "page-ranges"))
        } else {
            Vec::new()
        };
        Self {
            printer: text(settings, "printer").to_owned(),
            copies,
            landscape: orientation.contains("landscape"),
            paper,
            two_sided: matches!(text(settings, "duplex"), "horizontal" | "vertical"),
            page_ranges,
        }
    }

    /// GTK print settings (`GtkPrintSettings` keys, string values).
    pub fn settings_value(&self) -> Value {
        let ranges = self
            .page_ranges
            .iter()
            .map(|(first, last)| {
                if first == last {
                    first.to_string()
                } else {
                    format!("{first}-{last}")
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        let mut entries = vec![
            ("printer", Value::str(&self.printer)),
            ("n-copies", Value::str(self.copies.to_string())),
            ("orientation", Value::str(self.orientation_name())),
            ("paper-format", Value::str(self.paper.spec().0)),
            (
                "duplex",
                Value::str(if self.two_sided {
                    "horizontal"
                } else {
                    "simplex"
                }),
            ),
            (
                "print-pages",
                Value::str(if ranges.is_empty() { "all" } else { "ranges" }),
            ),
        ];
        if !ranges.is_empty() {
            entries.push(("page-ranges", Value::str(ranges)));
        }
        Value::properties(entries)
    }

    /// A GTK page setup for the chosen paper (millimetres).
    pub fn page_setup_value(&self) -> Value {
        let (name, display, width, height, _) = self.paper.spec();
        Value::properties([
            ("PPDName", Value::str("")),
            ("Name", Value::str(name)),
            ("DisplayName", Value::str(display)),
            ("Width", Value::F64(width)),
            ("Height", Value::F64(height)),
            ("MarginTop", Value::F64(6.35)),
            ("MarginBottom", Value::F64(6.35)),
            ("MarginLeft", Value::F64(6.35)),
            ("MarginRight", Value::F64(6.35)),
            ("Orientation", Value::str(self.orientation_name())),
        ])
    }

    fn orientation_name(&self) -> &'static str {
        if self.landscape {
            "landscape"
        } else {
            "portrait"
        }
    }

    pub fn job_options(&self) -> JobOptions {
        JobOptions {
            copies: self.copies,
            orientation: if self.landscape { 4 } else { 3 },
            media: self.paper.spec().4.to_owned(),
            sides: if self.two_sided {
                "two-sided-long-edge"
            } else {
                "one-sided"
            }
            .to_owned(),
            page_ranges: self
                .page_ranges
                .iter()
                .map(|&(first, last)| (first + 1, last + 1))
                .collect(),
        }
    }
}

/// The configured printers, or why there are none to show.
pub fn load_printers() -> Result<Vec<Printer>, String> {
    if !ipp::cups_available() {
        return Err("Printing needs CUPS, which is not running.".into());
    }
    ipp::read_printers(&ipp::user()).map_err(|error| error.to_string())
}

/// Longest the app may take to hand over a whole document.
const DOCUMENT_DEADLINE: Duration = Duration::from_secs(600);

/// The app's document, read only while `cancel` is quiet and before the
/// deadline: an app that never closes its pipe cannot keep the worker.
struct Document<'a> {
    file: std::fs::File,
    cancel: &'a Waker,
    deadline: Instant,
}

impl Read for Document<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        let (readable, cancelled) = {
            let mut fds = [
                PollFd::readable(self.file.as_fd()),
                PollFd::readable(self.cancel.as_fd()),
            ];
            crystal_sys::poll::wait(&mut fds, Some(left))?;
            (fds[0].is_ready(), fds[1].is_ready())
        };
        if cancelled {
            // Not `Interrupted`: copy loops retry that.
            return Err(io::Error::other("the print request was closed"));
        }
        if !readable {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the app did not finish sending the document",
            ));
        }
        self.file.read(buf)
    }
}

/// Sends the document in `fd` to CUPS. Blocks until it is queued, the
/// app stalls past [`DOCUMENT_DEADLINE`], or `cancel` wakes.
pub fn submit(
    settings: &PrintSettings,
    title: &str,
    fd: OwnedFd,
    cancel: &Waker,
) -> Result<i32, String> {
    if settings.printer.is_empty() {
        return Err("No printer was chosen.".into());
    }
    let mut document = Document {
        file: std::fs::File::from(fd),
        cancel,
        deadline: Instant::now() + DOCUMENT_DEADLINE,
    };
    let title = if title.trim().is_empty() {
        "Document"
    } else {
        title.trim()
    };
    let title: String = title.chars().take(200).collect();
    ipp::print_document(
        &settings.printer,
        &ipp::user(),
        &title,
        &settings.job_options(),
        &mut document,
    )
    .map_err(|error| error.to_string())
}

/// Request sent to `crystal-shell` to show the print dialog.
#[derive(Clone, Debug)]
pub struct PrintRequest {
    pub handle: String,
    pub title: String,
    pub app_id: String,
    pub printers: Result<Vec<Printer>, String>,
    pub settings: PrintSettings,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PrintMsg {
    Printer(usize),
    Copies(i32),
    Landscape(bool),
    Paper(Paper),
    TwoSided(bool),
    Confirm,
    Cancel,
}

/// What a dialog input did.
pub enum PrintOutcome {
    Unchanged,
    Changed,
    /// The dialog closed: the settings to print with, or `None` if cancelled.
    Done(Option<PrintSettings>),
}

pub struct PrintDialog {
    pub handle: String,
    title: String,
    app_id: String,
    printers: Vec<Printer>,
    error: Option<String>,
    settings: PrintSettings,
}

impl PrintDialog {
    pub fn new(req: PrintRequest) -> Self {
        let (mut printers, error) = match req.printers {
            Ok(printers) if printers.is_empty() => (
                Vec::new(),
                Some("No printers are set up. Add one in Refract › Printers.".into()),
            ),
            Ok(printers) => (printers, None),
            Err(message) => (Vec::new(), Some(message)),
        };
        printers.truncate(MAX_LISTED);
        let mut settings = req.settings;
        if !printers.iter().any(|p| p.name == settings.printer) {
            settings.printer = printers
                .iter()
                .find(|p| p.default)
                .or_else(|| printers.first())
                .map(|p| p.name.clone())
                .unwrap_or_default();
        }
        Self {
            handle: req.handle,
            title: req.title,
            app_id: req.app_id,
            printers,
            error,
            settings,
        }
    }

    fn confirm(&self) -> PrintOutcome {
        if self.settings.printer.is_empty() {
            PrintOutcome::Unchanged
        } else {
            PrintOutcome::Done(Some(self.settings.clone()))
        }
    }

    pub fn key(&mut self, event: &KeyEvent) -> PrintOutcome {
        match event.key {
            Key::Escape => PrintOutcome::Done(None),
            Key::Enter => self.confirm(),
            _ => PrintOutcome::Unchanged,
        }
    }

    pub fn update(&mut self, msg: PrintMsg) -> PrintOutcome {
        let settings = &mut self.settings;
        match msg {
            PrintMsg::Printer(index) => match self.printers.get(index) {
                Some(printer) => settings.printer = printer.name.clone(),
                None => return PrintOutcome::Unchanged,
            },
            PrintMsg::Copies(delta) => {
                let copies = (settings.copies as i32 + delta).clamp(1, MAX_COPIES as i32) as u32;
                if copies == settings.copies {
                    return PrintOutcome::Unchanged;
                }
                settings.copies = copies;
            }
            PrintMsg::Landscape(landscape) => settings.landscape = landscape,
            PrintMsg::Paper(paper) => settings.paper = paper,
            PrintMsg::TwoSided(two_sided) => settings.two_sided = two_sided,
            PrintMsg::Confirm => return self.confirm(),
            PrintMsg::Cancel => return PrintOutcome::Done(None),
        }
        PrintOutcome::Changed
    }

    pub fn view<M: Clone>(&self, viewport: Size, wrap: impl Fn(PrintMsg) -> M) -> Node<M> {
        let settings = &self.settings;
        let mut rows: Vec<Node<M>> = vec![
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(IconName::Print)
                            .with_size(20.0)
                            .with_color(ColorToken::Accent),
                    ),
                    Node::label(Label::new("Print").with_style(TextStyle::title())),
                ])
                .with_gap(10.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        ];
        let what = match (self.title.trim().is_empty(), self.app_id.is_empty()) {
            (false, false) => format!("“{}” from {}", self.title.trim(), self.app_id),
            (false, true) => format!("“{}”", self.title.trim()),
            (true, false) => format!("A document from {}", self.app_id),
            (true, true) => String::new(),
        };
        if !what.is_empty() {
            rows.push(
                Node::label(
                    Label::new(what)
                        .with_style(TextStyle::body())
                        .with_color(ColorToken::Text2)
                        .wrap(None),
                )
                .fill_width(),
            );
        }
        if let Some(error) = &self.error {
            rows.push(
                Node::label(Label::new(error).with_style(TextStyle::body()).wrap(None))
                    .fill_width(),
            );
        } else {
            let printers = self
                .printers
                .iter()
                .enumerate()
                .map(|(index, printer)| {
                    let button = Button::new(printer.label())
                        .with_icon(IconName::Print)
                        .on_click(wrap(PrintMsg::Printer(index)));
                    let button = if printer.name == settings.printer {
                        button.primary()
                    } else {
                        button.ghost()
                    };
                    Node::button(button).fill_width()
                })
                .collect();
            rows.push(Node::column(Column::new(printers).with_gap(4.0)).fill_width());
            let copies = Node::row(
                Row::new(vec![
                    Node::button(
                        Button::new("−")
                            .disabled(settings.copies <= 1)
                            .on_click(wrap(PrintMsg::Copies(-1))),
                    ),
                    Node::label(
                        Label::new(settings.copies.to_string()).with_style(TextStyle::body()),
                    ),
                    Node::button(
                        Button::new("+")
                            .disabled(settings.copies >= MAX_COPIES)
                            .on_click(wrap(PrintMsg::Copies(1))),
                    ),
                ])
                .with_gap(10.0)
                .with_align(Align::Center),
            );
            let mut group = vec![settings::row("Copies", copies)];
            // The app chooses the pages; the user sees which before
            // printing.
            if !settings.page_ranges.is_empty() {
                group.push(settings::row(
                    "Pages",
                    settings::value(pages_label(&settings.page_ranges)),
                ));
            }
            group.extend([
                settings::stacked_row(
                    "Orientation",
                    settings::segmented([
                        (
                            "Portrait",
                            !settings.landscape,
                            wrap(PrintMsg::Landscape(false)),
                        ),
                        (
                            "Landscape",
                            settings.landscape,
                            wrap(PrintMsg::Landscape(true)),
                        ),
                    ]),
                ),
                settings::stacked_row(
                    "Paper",
                    settings::segmented([
                        (
                            "A4",
                            settings.paper == Paper::A4,
                            wrap(PrintMsg::Paper(Paper::A4)),
                        ),
                        (
                            "US Letter",
                            settings.paper == Paper::Letter,
                            wrap(PrintMsg::Paper(Paper::Letter)),
                        ),
                    ]),
                ),
                settings::row(
                    "Print on both sides",
                    settings::switch(
                        settings.two_sided,
                        wrap(PrintMsg::TwoSided(!settings.two_sided)),
                    ),
                ),
            ]);
            rows.push(settings::group(group));
        }
        rows.push(
            Node::row(
                Row::new(vec![
                    Node::button(Button::new("Cancel").on_click(wrap(PrintMsg::Cancel))),
                    Node::button(
                        Button::new("Print")
                            .primary()
                            .disabled(settings.printer.is_empty())
                            .on_click(wrap(PrintMsg::Confirm)),
                    ),
                ])
                .with_gap(10.0)
                .with_justify(Justify::End)
                .with_align(Align::Center),
            )
            .fill_width(),
        );
        crystal_ui::widgets::dialog_card(rows, 14.0, 420.0, viewport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn page_ranges_read_as_the_user_counts() {
        assert_eq!(pages_label(&[(0, 2), (4, 4)]), "1–3, 5");
        assert_eq!(pages_label(&[]), "");
    }

    #[test]
    fn a_stalled_document_stops_on_cancel_and_deadline() {
        let (ours, theirs) = crystal_sys::net::UnixStream::pair().unwrap();
        let cancel = Waker::new().unwrap();
        let mut document = Document {
            file: std::fs::File::from(OwnedFd::from(ours)),
            cancel: &cancel,
            deadline: Instant::now() + Duration::from_secs(60),
        };
        let mut buf = [0; 8];
        (&theirs).write_all(b"%PDF").unwrap();
        assert_eq!(document.read(&mut buf).unwrap(), 4);
        // The app holds its end open and sends nothing more.
        cancel.wake();
        assert_eq!(
            document.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::Other
        );
        let _ = cancel.drain();
        document.deadline = Instant::now();
        assert_eq!(
            document.read(&mut buf).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        drop(theirs);
    }

    #[test]
    fn reads_and_writes_gtk_print_settings() {
        let settings = Value::properties([
            ("printer", Value::str("Office")),
            ("n-copies", Value::str("3")),
            ("orientation", Value::str("landscape")),
            ("duplex", Value::str("vertical")),
            ("print-pages", Value::str("ranges")),
            ("page-ranges", Value::str("0-2,4, bad,7-5")),
        ]);
        let page_setup = Value::properties([("Name", Value::str("na_letter"))]);
        let parsed = PrintSettings::from_portal(Some(&settings), Some(&page_setup));
        assert_eq!(
            parsed,
            PrintSettings {
                printer: "Office".into(),
                copies: 3,
                landscape: true,
                paper: Paper::Letter,
                two_sided: true,
                page_ranges: vec![(0, 2), (4, 4)],
            }
        );
        let written = parsed.settings_value();
        assert_eq!(text(Some(&written), "page-ranges"), "0-2,4");
        assert_eq!(text(Some(&written), "n-copies"), "3");
        assert_eq!(
            PrintSettings::from_portal(Some(&written), Some(&parsed.page_setup_value())),
            parsed
        );
        let job = parsed.job_options();
        assert_eq!(job.page_ranges, [(1, 3), (5, 5)]);
        assert_eq!(job.orientation, 4);
        assert_eq!(job.media, "na_letter_8.5x11in");
        assert_eq!(job.sides, "two-sided-long-edge");
    }

    #[test]
    fn dialog_picks_the_default_printer_and_bounds_copies() {
        let printer = |name: &str, default: bool| Printer {
            name: name.into(),
            info: String::new(),
            model: String::new(),
            state: ipp::PrinterState::Idle,
            message: String::new(),
            accepting: true,
            default,
        };
        let mut dialog = PrintDialog::new(PrintRequest {
            handle: "/r/1".into(),
            title: "Report".into(),
            app_id: "org.example.App".into(),
            printers: Ok(vec![printer("Home", false), printer("Office", true)]),
            settings: PrintSettings::from_portal(None, None),
        });
        assert_eq!(dialog.settings.printer, "Office");
        assert!(matches!(
            dialog.update(PrintMsg::Copies(-1)),
            PrintOutcome::Unchanged
        ));
        let _ = dialog.update(PrintMsg::Printer(0));
        let PrintOutcome::Done(Some(chosen)) = dialog.update(PrintMsg::Confirm) else {
            panic!("the dialog should confirm");
        };
        assert_eq!(chosen.printer, "Home");

        let mut empty = PrintDialog::new(PrintRequest {
            handle: "/r/2".into(),
            title: String::new(),
            app_id: String::new(),
            printers: Ok(Vec::new()),
            settings: PrintSettings::from_portal(None, None),
        });
        assert!(empty.error.is_some());
        assert!(matches!(
            empty.update(PrintMsg::Confirm),
            PrintOutcome::Unchanged
        ));
    }
}
