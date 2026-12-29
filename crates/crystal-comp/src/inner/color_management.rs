//! `wp_color_management_v1` (versions 1 to 3): clients learn the output's image
//! description (sRGB, or BT.2100 PQ while HDR is on, with the display's own
//! gamut and luminance as the target) and may describe their surfaces
//! parametrically. The GPU renderer converts described surfaces into the
//! composition space; the software renderer only takes sRGB-like content,
//! so with it only sRGB and gamma 2.2 are offered.
//!
//! ICC creators and Windows scRGB are not offered (no `icc_v2_v4` or
//! `windows_scrgb` feature); asking for them is a protocol error, as the
//! protocol requires. Windows-BT.2100 (version 3) is BT.2020 with PQ, so
//! the GPU renderer takes it. Version 2 replaces the ambiguous sRGB
//! transfer function with gamma 2.2, which is what Crystal shows anyway,
//! and sends 64-bit identities.

use super::{
    Arguments, ClientContext, Connection, Message, Object, Reader, ensure_new_id, protocol_error,
    protocol_error_code,
};

// Codes below are the `<enum name="error">` entry each message names.
use crate::desktop::{ColorPrimaries, SurfaceColor, Transfer};
use crate::sync::Locked;
use crystal_renderer::color::Primaries;
use std::collections::HashMap;
use std::io;

pub(super) const MANAGER_VERSION: u32 = 3;

// wp_color_manager_v1 enums.
const INTENT_PERCEPTUAL: u32 = 0;
const FEATURE_PARAMETRIC: u32 = 1;
const FEATURE_SET_LUMINANCES: u32 = 4;
const FEATURE_SET_MASTERING_DISPLAY_PRIMARIES: u32 = 5;
const FEATURE_WINDOWS_BT2100: u32 = 8;
const PRIMARIES_SRGB: u32 = 1;
const PRIMARIES_BT2020: u32 = 6;
const PRIMARIES_DISPLAY_P3: u32 = 9;
const TF_BT1886: u32 = 1;
const TF_GAMMA22: u32 = 2;
const TF_EXT_LINEAR: u32 = 5;
const TF_SRGB: u32 = 9;
const TF_ST2084_PQ: u32 = 11;
/// PQ content that states no peak is assumed to be mastered for this.
const DEFAULT_PQ_PEAK_NITS: u32 = 1000;

/// The output's image description, published by the compositor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputDescription {
    /// The signal is BT.2100 PQ; otherwise sRGB.
    pub hdr: bool,
    /// The display's own primaries (ICC profile or EDID).
    pub target_primaries: Option<Primaries>,
    /// SDR white in HDR mode, cd/m².
    pub sdr_white_nits: u32,
    /// The display's peak and black, from its EDID.
    pub max_nits: Option<u32>,
    pub min_nits_10000: Option<u32>,
}

impl Default for OutputDescription {
    fn default() -> Self {
        Self {
            hdr: false,
            target_primaries: None,
            sdr_white_nits: crystal_renderer::color::DEFAULT_SDR_WHITE_NITS,
            max_nits: None,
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
            },
            Self::Output(_) => SurfaceColor {
                transfer: Transfer::Srgb,
                primaries: ColorPrimaries::Srgb,
                max_nits: 0,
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
    luminances: Option<(u32, u32, u32)>,
    mastering_primaries: bool,
    mastering_max_nits: Option<u32>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

impl Params {
    fn finish(&self) -> io::Result<SurfaceColor> {
        let (Some(transfer), Some(primaries)) = (self.transfer, self.primaries) else {
            return Err(protocol_error_code(
                0,
                "wp_image_description_creator_params_v1: incomplete_set",
            ));
        };
        let stated = self
            .max_cll
            .or(self.mastering_max_nits)
            .or(self.luminances.map(|(_, max, _)| max));
        let max_nits = match transfer {
            Transfer::Pq => stated.unwrap_or(DEFAULT_PQ_PEAK_NITS).min(10_000),
            _ => stated.unwrap_or(0),
        };
        Ok(SurfaceColor {
            transfer,
            primaries,
            max_nits,
        })
    }
}

/// Converting non-sRGB content needs the GPU renderer.
fn converts(context: &ClientContext<'_>) -> bool {
    context.gpu.dmabuf.locked().is_some()
}

fn supported_transfers(context: &ClientContext<'_>, version: u32) -> &'static [u32] {
    match (converts(context), version >= 2) {
        (true, false) => &[TF_SRGB, TF_GAMMA22, TF_BT1886, TF_EXT_LINEAR, TF_ST2084_PQ],
        (true, true) => &[TF_GAMMA22, TF_BT1886, TF_EXT_LINEAR, TF_ST2084_PQ],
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
        &[PRIMARIES_SRGB, PRIMARIES_BT2020, PRIMARIES_DISPLAY_P3]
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
    let bt2100 = offers_bt2100(context, version).then_some(FEATURE_WINDOWS_BT2100);
    for feature in [
        FEATURE_PARAMETRIC,
        FEATURE_SET_LUMINANCES,
        FEATURE_SET_MASTERING_DISPLAY_PRIMARIES,
    ]
    .into_iter()
    .chain(bt2100)
    {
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

/// Sends `preferred_changed` to `surface`'s feedback objects.
pub(super) fn send_preferred_changed(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
) -> io::Result<()> {
    let identity = Description::Output(surface_output(context, surface)).identity();
    for (&id, object) in objects {
        match *object {
            // preferred_changed2 from version 2, preferred_changed before.
            Object::ColorFeedback {
                surface: s,
                version,
            } if s == surface && version >= 2 => {
                connection.send(id, 1, Arguments::new().uint(0).uint(identity))?;
            }
            Object::ColorFeedback { surface: s, .. } if s == surface => {
                connection.send(id, 0, Arguments::new().uint(identity))?;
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
        (Some(Object::ColorManager { .. }), 4 | 6) => {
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
                    let description = Description::Surface(color);
                    new_description(connection, objects, new_id, version, description)?;
                }
                1 => {
                    let tf = reader.uint()?;
                    if params.transfer.is_some() {
                        return Err(already());
                    }
                    params.transfer = Some(match tf {
                        TF_SRGB => Transfer::Srgb,
                        // On the software renderer gamma 2.2 shows as sRGB.
                        TF_GAMMA22 if converts(context) => Transfer::Gamma22,
                        TF_GAMMA22 => Transfer::Srgb,
                        TF_BT1886 if converts(context) => Transfer::Bt1886,
                        TF_EXT_LINEAR if converts(context) => Transfer::Linear,
                        TF_ST2084_PQ if converts(context) => Transfer::Pq,
                        _ => {
                            return Err(protocol_error_code(
                                3,
                                "wp_image_description_creator_params_v1: invalid_tf",
                            ));
                        }
                    });
                }
                2 | 4 => {
                    return Err(protocol_error_code(
                        2,
                        "wp_image_description_creator_params_v1: unsupported_feature",
                    ));
                }
                3 => {
                    let primaries = reader.uint()?;
                    if params.primaries.is_some() {
                        return Err(already());
                    }
                    params.primaries = Some(match primaries {
                        PRIMARIES_SRGB => ColorPrimaries::Srgb,
                        PRIMARIES_BT2020 if converts(context) => ColorPrimaries::Bt2020,
                        PRIMARIES_DISPLAY_P3 if converts(context) => ColorPrimaries::DisplayP3,
                        _ => {
                            return Err(protocol_error_code(
                                4,
                                "wp_image_description_creator_params_v1: invalid_primaries_named",
                            ));
                        }
                    });
                }
                5 => {
                    let (min, max, reference) = (reader.uint()?, reader.uint()?, reader.uint()?);
                    if params.luminances.is_some() {
                        return Err(already());
                    }
                    // min is in 0.0001 cd/m², max and reference in cd/m².
                    if u64::from(max) * 10_000 <= u64::from(min) || reference == 0 {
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
        _ => return Err(protocol_error("invalid wp_color_management_v1 request")),
    }
    Ok(())
}

/// A display's description changed: tells every output and surface
/// feedback object of this client.
pub(super) fn send_output_changed(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let mut outputs = false;
    let mut surfaces = Vec::new();
    for (&id, object) in objects {
        match *object {
            Object::ColorOutput { .. } => {
                connection.send(id, 0, Arguments::new())?;
                outputs = true;
            }
            Object::ColorFeedback { surface, .. } => surfaces.push(surface),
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
            if let Object::Output { version, .. } = object
                && *version >= 2
            {
                connection.send(id, 2, Arguments::new())?;
            }
        }
    }
    Ok(())
}
