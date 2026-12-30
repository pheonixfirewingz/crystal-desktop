//! `wp_color_management_v1` (versions 1 to 3): clients learn each output's
//! image description (sRGB, or BT.2100 PQ while HDR is on, with the display's
//! own gamut and luminance as the target) and may describe their surfaces
//! parametrically or via the Windows-scRGB / Windows-BT.2100 presets. The GPU
//! renderer converts described surfaces into the composition space; the
//! software renderer only takes sRGB-like content, so with it only sRGB and
//! gamma 2.2 are offered.
//!
//! ICC creators are not offered (no `icc_v2_v4` feature); asking for one is a
//! protocol error, as the protocol requires. Version 2 replaces the ambiguous
//! sRGB transfer function with gamma 2.2 / `compound_power_2_4` and sends
//! 64-bit identities.

use super::{
    Arguments, ClientContext, Connection, Message, Object, Reader, ensure_new_id, protocol_error,
    protocol_error_code,
};

// Codes below are the `<enum name="error">` entry each message names.
use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
use crate::sync::Locked;
use crystal_renderer::color::{Chromaticity, Primaries};
use std::collections::HashMap;
use std::io;

pub(super) const MANAGER_VERSION: u32 = 3;

// wp_color_manager_v1 enums.
const INTENT_PERCEPTUAL: u32 = 0;
const FEATURE_PARAMETRIC: u32 = 1;
const FEATURE_SET_PRIMARIES: u32 = 2;
const FEATURE_SET_TF_POWER: u32 = 3;
const FEATURE_SET_LUMINANCES: u32 = 4;
const FEATURE_SET_MASTERING_DISPLAY_PRIMARIES: u32 = 5;
const FEATURE_EXTENDED_TARGET_VOLUME: u32 = 6;
const FEATURE_WINDOWS_SCRGB: u32 = 7;
const FEATURE_WINDOWS_BT2100: u32 = 8;
const PRIMARIES_SRGB: u32 = 1;
const PRIMARIES_BT2020: u32 = 6;
const PRIMARIES_DCI_P3: u32 = 8;
const PRIMARIES_DISPLAY_P3: u32 = 9;
const PRIMARIES_ADOBE_RGB: u32 = 10;
const TF_BT1886: u32 = 1;
const TF_GAMMA22: u32 = 2;
const TF_EXT_LINEAR: u32 = 5;
const TF_SRGB: u32 = 9;
const TF_EXT_SRGB: u32 = 10;
const TF_ST2084_PQ: u32 = 11;
const TF_HLG: u32 = 13;
const TF_COMPOUND_POWER_2_4: u32 = 14;
/// PQ / HLG / scRGB content that states no peak is assumed to be mastered for this.
const DEFAULT_PQ_PEAK_NITS: u32 = 1000;
/// `wp_image_description_v1.cause.unsupported`.
const CAUSE_UNSUPPORTED: u32 = 1;

// frog_color_managed_surface enums (frog-color-management-v1).
const FROG_TF_UNDEFINED: u32 = 0;
const FROG_TF_SRGB: u32 = 1;
const FROG_TF_GAMMA22: u32 = 2;
const FROG_TF_ST2084_PQ: u32 = 3;
const FROG_TF_SCRGB_LINEAR: u32 = 4;
const FROG_PRIMARIES_UNDEFINED: u32 = 0;
const FROG_PRIMARIES_REC709: u32 = 1;
const FROG_PRIMARIES_REC2020: u32 = 2;
const FROG_INTENT_PERCEPTUAL: u32 = 0;

/// Per-surface state for `frog_color_managed_surface`.
pub(super) struct FrogSurface {
    surface: u32,
    transfer: Option<Transfer>,
    primaries: Option<ColorPrimaries>,
    max_nits: Option<u32>,
}

impl FrogSurface {
    fn new(surface: u32) -> Self {
        Self {
            surface,
            transfer: None,
            primaries: None,
            max_nits: None,
        }
    }

    fn surface_color(&self) -> Option<SurfaceColor> {
        if self.transfer.is_none() && self.primaries.is_none() {
            return None;
        }
        let transfer = self.transfer.unwrap_or(Transfer::Srgb);
        let primaries = self.primaries.unwrap_or(match transfer {
            Transfer::Pq => ColorPrimaries::Bt2020,
            _ => ColorPrimaries::Srgb,
        });
        let max_nits = match transfer {
            Transfer::Pq | Transfer::WindowsScrgb => {
                self.max_nits.unwrap_or(DEFAULT_PQ_PEAK_NITS).min(10_000)
            }
            _ => self.max_nits.unwrap_or(0).min(10_000),
        };
        let color = SurfaceColor {
            transfer,
            primaries,
            max_nits,
            reference_nits: 0,
        };
        (!color.is_srgb()).then_some(color)
    }
}

/// The output's image description, published by the compositor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputDescription {
    /// The signal is BT.2100 PQ; otherwise sRGB.
    pub hdr: bool,
    /// The display's own primaries (ICC profile or EDID).
    pub target_primaries: Option<Primaries>,
    /// SDR white in HDR mode, cd/m².
    pub sdr_white_nits: u32,
    /// The display's peak, full-frame average, and black, from its EDID.
    pub max_nits: Option<u32>,
    pub max_fall_nits: Option<u32>,
    pub min_nits_10000: Option<u32>,
}

impl Default for OutputDescription {
    fn default() -> Self {
        Self {
            hdr: false,
            target_primaries: None,
            sdr_white_nits: crystal_renderer::color::DEFAULT_SDR_WHITE_NITS,
            max_nits: None,
            max_fall_nits: None,
            min_nits_10000: None,
        }
    }
}

/// What an image description object describes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Description {
    /// Made by a client: may be set on its surfaces.
    Surface(SurfaceColor),
    /// The output's (or the preferred) description: may also be inspected
    /// with `get_information`.
    Output(OutputDescription),
}

impl Description {
    fn surface_color(&self) -> SurfaceColor {
        match *self {
            Self::Surface(color) => color,
            Self::Output(output) if output.hdr => SurfaceColor {
                transfer: Transfer::Pq,
                primaries: ColorPrimaries::Bt2020,
                max_nits: output.max_nits.unwrap_or(DEFAULT_PQ_PEAK_NITS),
                reference_nits: output.sdr_white_nits,
            },
            Self::Output(_) => SurfaceColor {
                transfer: Transfer::Srgb,
                primaries: ColorPrimaries::Srgb,
                max_nits: 0,
                reference_nits: 0,
            },
        }
    }

    /// Equal descriptions have equal identities (`ready.identity`).
    fn identity(&self) -> u32 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        match self {
            Self::Surface(color) => (0u8, color).hash(&mut hasher),
            Self::Output(output) => {
                // Two outputs that show the same thing are the same image.
                let color = self.surface_color();
                (0u8, color).hash(&mut hasher);
                if let Some(primaries) = output.target_primaries {
                    for c in [
                        primaries.red,
                        primaries.green,
                        primaries.blue,
                        primaries.white,
                    ] {
                        ((c.x * 1e6) as i64, (c.y * 1e6) as i64).hash(&mut hasher);
                    }
                }
                (
                    output.sdr_white_nits,
                    output.max_nits,
                    output.max_fall_nits,
                    output.min_nits_10000,
                )
                    .hash(&mut hasher);
            }
        }
        (hasher.finish() as u32) | 1
    }
}

/// A `wp_image_description_creator_params_v1` being filled in.
#[derive(Default)]
pub(super) struct Params {
    version: u32,
    transfer: Option<Transfer>,
    primaries: Option<ColorPrimaries>,
    primaries_unsupported: bool,
    luminances: Option<(u32, u32, u32)>,
    mastering_primaries: bool,
    mastering_max_nits: Option<u32>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

impl Params {
    fn finish(&self) -> io::Result<Option<SurfaceColor>> {
        let (Some(transfer), Some(primaries)) = (self.transfer, self.primaries) else {
            return Err(protocol_error_code(
                0,
                "wp_image_description_creator_params_v1: incomplete_set",
            ));
        };
        if self.primaries_unsupported {
            return Ok(None);
        }
        let stated = self
            .max_cll
            .or(self.mastering_max_nits)
            .or(self.luminances.map(|(_, max, _)| max));
        let max_nits = match transfer {
            Transfer::Pq | Transfer::Hlg | Transfer::WindowsScrgb => {
                stated.unwrap_or(DEFAULT_PQ_PEAK_NITS).min(10_000)
            }
            _ => stated.unwrap_or(0).min(10_000),
        };
        let reference_nits = self.luminances.map_or(0, |(_, _, reference)| reference);
        let color = SurfaceColor {
            transfer,
            primaries,
            max_nits,
            reference_nits,
        };
        Ok(Some(color))
    }
}

/// Maps arbitrary CIE 1931 xy primaries from `set_primaries` to the closest
/// gamut the GPU shader converts, rejecting degenerate or non-physical values.
fn match_primaries(primaries: Primaries) -> Option<ColorPrimaries> {
    let points = [
        primaries.red,
        primaries.green,
        primaries.blue,
        primaries.white,
    ];
    if points
        .iter()
        .any(|c| !c.x.is_finite() || !c.y.is_finite() || c.y <= 0.0)
    {
        return None;
    }
    let area = (primaries.red.x - primaries.blue.x) * (primaries.green.y - primaries.blue.y)
        - (primaries.green.x - primaries.blue.x) * (primaries.red.y - primaries.blue.y);
    if area.abs() < 1e-4 {
        return None;
    }
    let distance = |candidate: Primaries| -> f64 {
        let dist = |a: Chromaticity, b: Chromaticity| (a.x - b.x).hypot(a.y - b.y);
        dist(primaries.red, candidate.red)
            + dist(primaries.green, candidate.green)
            + dist(primaries.blue, candidate.blue)
            + dist(primaries.white, candidate.white)
    };
    let candidates = [
        (Primaries::SRGB, ColorPrimaries::Srgb),
        (Primaries::BT2020, ColorPrimaries::Bt2020),
        (Primaries::DISPLAY_P3, ColorPrimaries::DisplayP3),
        (Primaries::DCI_P3, ColorPrimaries::DciP3),
        (Primaries::ADOBE_RGB, ColorPrimaries::AdobeRgb),
    ];
    candidates
        .into_iter()
        .min_by(|(a, _), (b, _)| distance(*a).total_cmp(&distance(*b)))
        .map(|(_, named)| named)
}

/// Converting non-sRGB content needs the GPU renderer.
pub(super) fn converts(context: &ClientContext<'_>) -> bool {
    context.gpu.dmabuf.locked().is_some()
}

fn supported_transfers(context: &ClientContext<'_>, version: u32) -> &'static [u32] {
    match (converts(context), version >= 2) {
        (true, false) => &[
            TF_SRGB,
            TF_EXT_SRGB,
            TF_GAMMA22,
            TF_BT1886,
            TF_EXT_LINEAR,
            TF_ST2084_PQ,
            TF_HLG,
        ],
        (true, true) => &[
            TF_GAMMA22,
            TF_COMPOUND_POWER_2_4,
            TF_BT1886,
            TF_EXT_LINEAR,
            TF_ST2084_PQ,
            TF_HLG,
        ],
        (false, false) => &[TF_SRGB, TF_GAMMA22],
        (false, true) => &[TF_GAMMA22],
    }
}

/// Windows-BT.2100: BT.2020 primaries, PQ, a 203 cd/m² reference white.
fn offers_bt2100(context: &ClientContext<'_>, version: u32) -> bool {
    version >= 3 && converts(context)
}

fn supported_primaries(context: &ClientContext<'_>) -> &'static [u32] {
    if converts(context) {
        &[
            PRIMARIES_SRGB,
            PRIMARIES_BT2020,
            PRIMARIES_DCI_P3,
            PRIMARIES_DISPLAY_P3,
            PRIMARIES_ADOBE_RGB,
        ]
    } else {
        &[PRIMARIES_SRGB]
    }
}

/// Sent once when a client binds `wp_color_manager_v1`.
pub(super) fn send_capabilities(
    connection: &mut Connection,
    id: u32,
    version: u32,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    connection.send(id, 0, Arguments::new().uint(INTENT_PERCEPTUAL))?;
    let gpu = converts(context);
    let gpu_features: &[u32] = if gpu {
        &[
            FEATURE_PARAMETRIC,
            FEATURE_SET_PRIMARIES,
            FEATURE_SET_TF_POWER,
            FEATURE_SET_LUMINANCES,
            FEATURE_SET_MASTERING_DISPLAY_PRIMARIES,
            FEATURE_EXTENDED_TARGET_VOLUME,
            FEATURE_WINDOWS_SCRGB,
        ]
    } else {
        &[
            FEATURE_PARAMETRIC,
            FEATURE_SET_LUMINANCES,
            FEATURE_SET_MASTERING_DISPLAY_PRIMARIES,
        ]
    };
    let bt2100 = offers_bt2100(context, version).then_some(FEATURE_WINDOWS_BT2100);
    for feature in gpu_features.iter().copied().chain(bt2100) {
        connection.send(id, 1, Arguments::new().uint(feature))?;
    }
    for &tf in supported_transfers(context, version) {
        connection.send(id, 2, Arguments::new().uint(tf))?;
    }
    for &primaries in supported_primaries(context) {
        connection.send(id, 3, Arguments::new().uint(primaries))?;
    }
    connection.send(id, 4, Arguments::new())
}

fn current_output(context: &ClientContext<'_>) -> OutputDescription {
    context.gpu.color.locked().1
}

/// Display `head`'s description: the primary's for `0`, or for a display
/// the compositor has not described.
fn head_output(context: &ClientContext<'_>, head: u32) -> OutputDescription {
    if head != 0 {
        let name = context
            .gpu
            .heads
            .locked()
            .head(head)
            .map(|head| head.name.clone());
        if let Some(name) = name
            && let Some(&(_, description)) = context
                .gpu
                .head_colors
                .locked()
                .iter()
                .find(|(connector, _)| *connector == name)
        {
            return description;
        }
    }
    current_output(context)
}

/// The description preferred for `surface`: its display's.
fn surface_output(context: &ClientContext<'_>, surface: u32) -> OutputDescription {
    head_output(
        context,
        context.surface_heads.get(&surface).copied().unwrap_or(0),
    )
}

/// Sends `preferred_metadata` on a `frog_color_managed_surface`.
fn send_frog_preferred_metadata(
    connection: &mut Connection,
    id: u32,
    output: &OutputDescription,
) -> io::Result<()> {
    let coord = |value: f64| (value * 50_000.0).round().clamp(0.0, 65_535.0) as u32;
    let (tf, primaries, max_lum, min_lum, max_fall) = if output.hdr {
        let max = output.max_nits.unwrap_or(DEFAULT_PQ_PEAK_NITS).min(65_535);
        (
            FROG_TF_ST2084_PQ,
            output.target_primaries.unwrap_or(Primaries::BT2020),
            max,
            output.min_nits_10000.unwrap_or(50).min(65_535),
            output.max_fall_nits.unwrap_or(max).min(65_535),
        )
    } else {
        (
            FROG_TF_GAMMA22,
            output.target_primaries.unwrap_or(Primaries::SRGB),
            0,
            0,
            0,
        )
    };
    connection.send(
        id,
        0,
        Arguments::new()
            .uint(tf)
            .uint(coord(primaries.red.x))
            .uint(coord(primaries.red.y))
            .uint(coord(primaries.green.x))
            .uint(coord(primaries.green.y))
            .uint(coord(primaries.blue.x))
            .uint(coord(primaries.blue.y))
            .uint(coord(primaries.white.x))
            .uint(coord(primaries.white.y))
            .uint(max_lum)
            .uint(min_lum)
            .uint(max_fall),
    )
}

/// Sends `preferred_changed` / `preferred_metadata` to `surface`'s feedback
/// and `frog_color_managed_surface` objects.
pub(super) fn send_preferred_changed(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
) -> io::Result<()> {
    let output = surface_output(context, surface);
    let identity = Description::Output(output).identity();
    for (&id, object) in objects {
        match object {
            // preferred_changed2 from version 2, preferred_changed before.
            Object::ColorFeedback {
                surface: s,
                version,
            } if *s == surface && *version >= 2 => {
                connection.send(id, 1, Arguments::new().uint(0).uint(identity))?;
            }
            Object::ColorFeedback { surface: s, .. } if *s == surface => {
                connection.send(id, 0, Arguments::new().uint(identity))?;
            }
            Object::FrogColorSurface(frog) if frog.surface == surface => {
                send_frog_preferred_metadata(connection, id, &output)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn new_description(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    id: u32,
    version: u32,
    description: Description,
) -> io::Result<()> {
    ensure_new_id(objects, id)?;
    objects.insert(
        id,
        Object::ImageDescription {
            description: Some(description),
            version,
        },
    );
    connection.register_interface(id, "wp_image_description_v1");
    let identity = description.identity();
    if version >= 2 {
        // ready2(identity_hi, identity_lo)
        connection.send(id, 2, Arguments::new().uint(0).uint(identity))
    } else {
        // ready(identity)
        connection.send(id, 1, Arguments::new().uint(identity))
    }
}

fn surface_exists(objects: &HashMap<u32, Object>, surface: u32) -> io::Result<()> {
    if matches!(objects.get(&surface), Some(Object::Surface { .. })) {
        Ok(())
    } else {
        Err(protocol_error("wp_color_manager_v1: not a wl_surface"))
    }
}

fn chromaticity_args(arguments: Arguments, primaries: &Primaries) -> Arguments {
    let million = |value: f64| (value * 1e6).round() as i32;
    [
        primaries.red,
        primaries.green,
        primaries.blue,
        primaries.white,
    ]
    .into_iter()
    .fold(arguments, |arguments, c| {
        arguments.int(million(c.x)).int(million(c.y))
    })
}

/// `get_information` on an output description: the events of
/// `wp_image_description_info_v1`, ending with its destructor `done`.
fn send_information(
    connection: &mut Connection,
    id: u32,
    version: u32,
    output: &OutputDescription,
) -> io::Result<()> {
    connection.register_interface(id, "wp_image_description_info_v1");
    let (signal, named, tf, luminances) = if output.hdr {
        (
            Primaries::BT2020,
            PRIMARIES_BT2020,
            TF_ST2084_PQ,
            // min 0.005 cd/m², max 10000, reference = SDR white.
            (50, 10_000, output.sdr_white_nits),
        )
    } else {
        // From version 2, the display's sRGB is named for what it is.
        let tf = if version >= 2 { TF_GAMMA22 } else { TF_SRGB };
        (Primaries::SRGB, PRIMARIES_SRGB, tf, (2000, 80, 80))
    };
    connection.send(id, 2, chromaticity_args(Arguments::new(), &signal))?;
    connection.send(id, 3, Arguments::new().uint(named))?;
    connection.send(id, 5, Arguments::new().uint(tf))?;
    connection.send(
        id,
        6,
        Arguments::new()
            .uint(luminances.0)
            .uint(luminances.1)
            .uint(luminances.2),
    )?;
    let target = output.target_primaries.unwrap_or(signal);
    connection.send(id, 7, chromaticity_args(Arguments::new(), &target))?;
    let (target_min, target_max) = if output.hdr {
        (
            output.min_nits_10000.unwrap_or(50),
            output.max_nits.unwrap_or(DEFAULT_PQ_PEAK_NITS),
        )
    } else {
        (luminances.0, luminances.1)
    };
    connection.send(
        id,
        8,
        Arguments::new().uint(target_min).uint(target_max.max(1)),
    )?;
    if output.hdr
        && let Some(max) = output.max_nits
    {
        connection.send(id, 9, Arguments::new().uint(max))?;
    }
    if output.hdr
        && let Some(fall) = output.max_fall_nits
    {
        connection.send(id, 10, Arguments::new().uint(fall))?;
    }
    connection.send(id, 0, Arguments::new())?;
    connection.unregister_interface(id);
    Ok(())
}

/// Requests on every `wp_color_management_v1` interface.
pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: &Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    let destroy = |connection: &mut Connection, objects: &mut HashMap<u32, Object>| {
        objects.remove(&id);
        connection.unregister_interface(id);
    };
    match (objects.get(&id), message.opcode) {
        // wp_color_manager_v1
        (Some(Object::ColorManager { .. }), 0) => destroy(connection, objects),
        (Some(&Object::ColorManager { version }), 1) => {
            let new_id = reader.uint()?;
            let output = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let Some(&Object::Output { head, .. }) = objects.get(&output) else {
                return Err(protocol_error(
                    "wp_color_manager_v1.get_output: not a wl_output",
                ));
            };
            objects.insert(new_id, Object::ColorOutput { version, head });
            connection.register_interface(new_id, "wp_color_management_output_v1");
        }
        (Some(Object::ColorManager { .. }), 2) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            surface_exists(objects, surface)?;
            if objects.values().any(|object| {
                matches!(object, Object::ColorSurface { surface: existing } if *existing == surface)
            }) {
                return Err(protocol_error_code(1, "wp_color_manager_v1: surface_exists"));
            }
            objects.insert(new_id, Object::ColorSurface { surface });
            connection.register_interface(new_id, "wp_color_management_surface_v1");
        }
        (Some(&Object::ColorManager { version }), 3) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            surface_exists(objects, surface)?;
            objects.insert(new_id, Object::ColorFeedback { surface, version });
            connection.register_interface(new_id, "wp_color_management_surface_feedback_v1");
        }
        (Some(Object::ColorManager { .. }), 4) => {
            return Err(protocol_error_code(
                0,
                "wp_color_manager_v1: unsupported_feature",
            ));
        }
        (Some(&Object::ColorManager { version }), 5) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let params = Params {
                version,
                ..Params::default()
            };
            objects.insert(new_id, Object::ColorParams(Box::new(params)));
            connection.register_interface(new_id, "wp_image_description_creator_params_v1");
        }
        // create_windows_scrgb: sRGB/BT.709 primaries, extended linear where
        // 1.0 is 80 cd/m² and 125.0 is 10000 cd/m².
        (Some(&Object::ColorManager { version }), 6) => {
            if !converts(context) {
                return Err(protocol_error_code(
                    0,
                    "wp_color_manager_v1: unsupported_feature",
                ));
            }
            let new_id = reader.uint()?;
            let color = SurfaceColor {
                transfer: Transfer::WindowsScrgb,
                primaries: ColorPrimaries::Srgb,
                max_nits: DEFAULT_PQ_PEAK_NITS,
                reference_nits: 80,
            };
            new_description(
                connection,
                objects,
                new_id,
                version,
                Description::Surface(color),
            )?;
        }

        // get_image_description (version 2): nothing Crystal offers makes
        // a wp_image_description_reference_v1, so no object can be one.
        (Some(Object::ColorManager { version }), 7) if *version >= 2 => {
            return Err(protocol_error(
                "wp_color_manager_v1.get_image_description: not an image description reference",
            ));
        }
        // create_windows_bt2100 (version 3).
        (Some(&Object::ColorManager { version }), 8) if version >= 3 => {
            if !offers_bt2100(context, version) {
                return Err(protocol_error_code(
                    0,
                    "wp_color_manager_v1: unsupported_feature",
                ));
            }
            let new_id = reader.uint()?;
            let color = SurfaceColor {
                transfer: Transfer::Pq,
                primaries: ColorPrimaries::Bt2020,
                max_nits: DEFAULT_PQ_PEAK_NITS,
                reference_nits: 203,
            };
            new_description(
                connection,
                objects,
                new_id,
                version,
                Description::Surface(color),
            )?;
        }

        // wp_color_management_output_v1
        (Some(Object::ColorOutput { .. }), 0) => destroy(connection, objects),
        (Some(&Object::ColorOutput { version, head }), 1) => {
            let new_id = reader.uint()?;
            let output = head_output(context, head);
            new_description(
                connection,
                objects,
                new_id,
                version,
                Description::Output(output),
            )?;
        }

        // wp_color_management_surface_v1
        (Some(Object::ColorSurface { surface }), 0) => {
            let surface = *surface;
            // Destroying it unsets the description at the next commit.
            if matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                context.pending_surface_colors.insert(surface, None);
            }
            destroy(connection, objects);
        }
        (Some(Object::ColorSurface { surface }), 1) => {
            let surface = *surface;
            let description = reader.uint()?;
            let intent = reader.uint()?;
            if intent != INTENT_PERCEPTUAL {
                return Err(protocol_error_code(
                    0,
                    "wp_color_management_surface_v1: render_intent",
                ));
            }
            let Some(Object::ImageDescription {
                description: Some(description),
                ..
            }) = objects.get(&description)
            else {
                return Err(protocol_error_code(
                    1,
                    "wp_color_management_surface_v1: image_description",
                ));
            };
            let color = description.surface_color();
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error_code(
                    2,
                    "wp_color_management_surface_v1: inert",
                ));
            }
            context
                .pending_surface_colors
                .insert(surface, (!color.is_srgb()).then_some(color));
        }
        (Some(Object::ColorSurface { surface }), 2) => {
            let surface = *surface;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error_code(
                    2,
                    "wp_color_management_surface_v1: inert",
                ));
            }
            context.pending_surface_colors.insert(surface, None);
        }

        // wp_color_management_surface_feedback_v1
        (Some(Object::ColorFeedback { .. }), 0) => destroy(connection, objects),
        (Some(&Object::ColorFeedback { surface, version }), 1 | 2) => {
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error_code(
                    0,
                    "wp_color_management_surface_feedback_v1: inert",
                ));
            }
            let new_id = reader.uint()?;
            let output = surface_output(context, surface);
            new_description(
                connection,
                objects,
                new_id,
                version,
                Description::Output(output),
            )?;
        }

        // wp_image_description_creator_params_v1
        (Some(Object::ColorParams(_)), opcode) => {
            let Some(Object::ColorParams(params)) = objects.get_mut(&id) else {
                unreachable!("matched above");
            };
            let already =
                || protocol_error_code(1, "wp_image_description_creator_params_v1: already_set");
            match opcode {
                0 => {
                    let new_id = reader.uint()?;
                    let color = params.finish()?;
                    let version = params.version;
                    destroy(connection, objects);
                    if let Some(color) = color {
                        let description = Description::Surface(color);
                        new_description(connection, objects, new_id, version, description)?;
                    } else {
                        ensure_new_id(objects, new_id)?;
                        objects.insert(
                            new_id,
                            Object::ImageDescription {
                                description: None,
                                version,
                            },
                        );
                        connection.register_interface(new_id, "wp_image_description_v1");
                        connection.send(
                            new_id,
                            0,
                            Arguments::new()
                                .uint(CAUSE_UNSUPPORTED)
                                .string("unsupported primaries"),
                        )?;
                    }
                }
                1 => {
                    let tf = reader.uint()?;
                    if params.transfer.is_some() {
                        return Err(already());
                    }
                    if !supported_transfers(context, params.version).contains(&tf) {
                        return Err(protocol_error_code(
                            3,
                            "wp_image_description_creator_params_v1: invalid_tf",
                        ));
                    }
                    params.transfer = Some(match tf {
                        TF_SRGB | TF_EXT_SRGB | TF_COMPOUND_POWER_2_4 => Transfer::Srgb,
                        // On the software renderer gamma 2.2 shows as sRGB.
                        TF_GAMMA22 if converts(context) => Transfer::Gamma22,
                        TF_GAMMA22 => Transfer::Srgb,
                        TF_BT1886 => Transfer::Bt1886,
                        TF_EXT_LINEAR => Transfer::Linear,
                        TF_ST2084_PQ => Transfer::Pq,
                        TF_HLG => Transfer::Hlg,
                        _ => unreachable!("checked against supported_transfers"),
                    });
                }
                2 => {
                    if !converts(context) {
                        return Err(protocol_error_code(
                            2,
                            "wp_image_description_creator_params_v1: unsupported_feature",
                        ));
                    }
                    let eexp = reader.uint()?;
                    if params.transfer.is_some() {
                        return Err(already());
                    }
                    if !(10_000..=100_000).contains(&eexp) {
                        return Err(protocol_error_code(
                            3,
                            "wp_image_description_creator_params_v1: invalid_tf",
                        ));
                    }
                    params.transfer = Some(Transfer::Power(eexp));
                }
                3 => {
                    let primaries = reader.uint()?;
                    if params.primaries.is_some() {
                        return Err(already());
                    }
                    if !supported_primaries(context).contains(&primaries) {
                        return Err(protocol_error_code(
                            4,
                            "wp_image_description_creator_params_v1: invalid_primaries_named",
                        ));
                    }
                    params.primaries = Some(match primaries {
                        PRIMARIES_SRGB => ColorPrimaries::Srgb,
                        PRIMARIES_BT2020 => ColorPrimaries::Bt2020,
                        PRIMARIES_DCI_P3 => ColorPrimaries::DciP3,
                        PRIMARIES_DISPLAY_P3 => ColorPrimaries::DisplayP3,
                        PRIMARIES_ADOBE_RGB => ColorPrimaries::AdobeRgb,
                        _ => unreachable!("checked against supported_primaries"),
                    });
                }
                4 => {
                    if !converts(context) {
                        return Err(protocol_error_code(
                            2,
                            "wp_image_description_creator_params_v1: unsupported_feature",
                        ));
                    }
                    let coord =
                        |r: &mut Reader<'_>| -> io::Result<f64> { Ok(f64::from(r.int()?) * 1e-6) };
                    let primaries = Primaries {
                        red: Chromaticity {
                            x: coord(&mut reader)?,
                            y: coord(&mut reader)?,
                        },
                        green: Chromaticity {
                            x: coord(&mut reader)?,
                            y: coord(&mut reader)?,
                        },
                        blue: Chromaticity {
                            x: coord(&mut reader)?,
                            y: coord(&mut reader)?,
                        },
                        white: Chromaticity {
                            x: coord(&mut reader)?,
                            y: coord(&mut reader)?,
                        },
                    };
                    if params.primaries.is_some() {
                        return Err(already());
                    }
                    match match_primaries(primaries) {
                        Some(matched) => params.primaries = Some(matched),
                        None => {
                            params.primaries = Some(ColorPrimaries::Srgb);
                            params.primaries_unsupported = true;
                        }
                    }
                }
                5 => {
                    let (min, max, reference) = (reader.uint()?, reader.uint()?, reader.uint()?);
                    if params.luminances.is_some() {
                        return Err(already());
                    }
                    // min is in 0.0001 cd/m², max and reference in cd/m².
                    if u64::from(max) * 10_000 <= u64::from(min)
                        || u64::from(reference) * 10_000 <= u64::from(min)
                        || reference == 0
                    {
                        return Err(protocol_error_code(
                            5,
                            "wp_image_description_creator_params_v1: invalid_luminance",
                        ));
                    }
                    params.luminances = Some((min, max, reference));
                }
                6 => {
                    for _ in 0..8 {
                        reader.int()?;
                    }
                    if std::mem::replace(&mut params.mastering_primaries, true) {
                        return Err(already());
                    }
                }
                7 => {
                    let (min, max) = (reader.uint()?, reader.uint()?);
                    if params.mastering_max_nits.is_some() {
                        return Err(already());
                    }
                    if u64::from(max) * 10_000 <= u64::from(min) {
                        return Err(protocol_error_code(
                            5,
                            "wp_image_description_creator_params_v1: invalid_luminance",
                        ));
                    }
                    params.mastering_max_nits = Some(max);
                }
                8 => {
                    let value = reader.uint()?;
                    if params.max_cll.replace(value).is_some() {
                        return Err(already());
                    }
                }
                9 => {
                    let value = reader.uint()?;
                    if params.max_fall.replace(value).is_some() {
                        return Err(already());
                    }
                }
                _ => {
                    return Err(protocol_error(
                        "invalid wp_image_description_creator_params_v1 opcode",
                    ));
                }
            }
        }

        // wp_image_description_v1
        (Some(Object::ImageDescription { .. }), 0) => destroy(connection, objects),
        (
            Some(&Object::ImageDescription {
                description,
                version,
            }),
            1,
        ) => {
            let Some(Description::Output(output)) = description else {
                return Err(protocol_error_code(
                    1,
                    "wp_image_description_v1: no_information",
                ));
            };
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            send_information(connection, new_id, version, &output)?;
        }

        // frog_color_management_factory_v1
        (Some(Object::FrogColorManager), 0) => destroy(connection, objects),
        (Some(Object::FrogColorManager), 1) => {
            let surface = reader.uint()?;
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            surface_exists(objects, surface)?;
            objects.insert(
                new_id,
                Object::FrogColorSurface(Box::new(FrogSurface::new(surface))),
            );
            connection.register_interface(new_id, "frog_color_managed_surface");
            let output = surface_output(context, surface);
            send_frog_preferred_metadata(connection, new_id, &output)?;
        }

        // frog_color_managed_surface
        (Some(Object::FrogColorSurface(_)), opcode) => {
            if opcode == 0 {
                let surface = match objects.get(&id) {
                    Some(Object::FrogColorSurface(frog)) => frog.surface,
                    _ => unreachable!("matched above"),
                };
                if matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    context.pending_surface_colors.insert(surface, None);
                }
                destroy(connection, objects);
                return Ok(());
            }
            let Some(Object::FrogColorSurface(frog)) = objects.get_mut(&id) else {
                unreachable!("matched above");
            };
            let surface = frog.surface;
            match opcode {
                1 => {
                    let tf = reader.uint()?;
                    frog.transfer = match tf {
                        FROG_TF_UNDEFINED => None,
                        FROG_TF_SRGB => Some(Transfer::Srgb),
                        FROG_TF_GAMMA22 => Some(Transfer::Gamma22),
                        FROG_TF_ST2084_PQ => Some(Transfer::Pq),
                        FROG_TF_SCRGB_LINEAR => Some(Transfer::WindowsScrgb),
                        _ => {
                            return Err(protocol_error(
                                "frog_color_managed_surface: invalid transfer_function",
                            ));
                        }
                    };
                }
                2 => {
                    let primaries = reader.uint()?;
                    frog.primaries = match primaries {
                        FROG_PRIMARIES_UNDEFINED => None,
                        FROG_PRIMARIES_REC709 => Some(ColorPrimaries::Srgb),
                        FROG_PRIMARIES_REC2020 => Some(ColorPrimaries::Bt2020),
                        _ => {
                            return Err(protocol_error(
                                "frog_color_managed_surface: invalid primaries",
                            ));
                        }
                    };
                }
                3 => {
                    let intent = reader.uint()?;
                    if intent != FROG_INTENT_PERCEPTUAL {
                        return Err(protocol_error(
                            "frog_color_managed_surface: invalid render_intent",
                        ));
                    }
                }
                4 => {
                    for _ in 0..8 {
                        reader.uint()?;
                    }
                    let max_mastering = reader.uint()?;
                    let _min_mastering = reader.uint()?;
                    let max_cll = reader.uint()?;
                    let _max_fall = reader.uint()?;
                    frog.max_nits = (max_cll > 0)
                        .then_some(max_cll)
                        .or((max_mastering > 0).then_some(max_mastering));
                }
                _ => return Err(protocol_error("invalid frog_color_managed_surface request")),
            }
            let color = frog.surface_color();
            if matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                context.pending_surface_colors.insert(surface, color);
            }
        }
        _ => return Err(protocol_error("invalid wp_color_management_v1 request")),
    }
    Ok(())
}

/// A display's description changed: tells every output, surface feedback,
/// and `frog_color_managed_surface` object of this client.
pub(super) fn send_output_changed(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let live_heads: Vec<u32> = context
        .gpu
        .heads
        .locked()
        .heads
        .iter()
        .map(|head| head.id)
        .collect();
    let is_live = |head: u32| head == 0 || live_heads.contains(&head);
    let mut outputs = false;
    let mut surfaces = Vec::new();
    for (&id, object) in objects {
        match object {
            Object::ColorOutput { head, .. } if is_live(*head) => {
                connection.send(id, 0, Arguments::new())?;
                outputs = true;
            }
            Object::ColorFeedback { surface, .. } => surfaces.push(*surface),
            Object::FrogColorSurface(frog) => surfaces.push(frog.surface),
            _ => {}
        }
    }
    surfaces.sort_unstable();
    surfaces.dedup();
    for surface in surfaces {
        send_preferred_changed(connection, objects, context, surface)?;
    }
    // image_description_changed is followed by wl_output.done.
    if outputs {
        for (&id, object) in objects {
            if let Object::Output { version, head } = object
                && *version >= 2
                && is_live(*head)
            {
                connection.send(id, 2, Arguments::new())?;
            }
        }
    }
    Ok(())
}
