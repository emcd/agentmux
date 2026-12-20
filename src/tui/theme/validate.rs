//! Pairwise legibility validation for resolved schemes, evaluated at
//! reference values against scheme-determined backgrounds.

use super::{
    ColorDepth, ColorSchemeDef, Role, contrast_ratio, is_legacy_color_scheme,
    reference_rgb, resolve_color_scheme,
};

/// Minimum contrast for ordinary body text against a declared root
/// background.
pub const TEXT_CONTRAST_FLOOR: f64 = 4.5;
/// Minimum contrast for bold content labels against a declared root
/// background.
pub const CONTENT_CONTRAST_FLOOR: f64 = 3.0;
/// Minimum contrast for de-emphasized text against scheme-determined
/// backgrounds.
pub const MUTED_CONTRAST_FLOOR: f64 = 3.0;
/// Minimum contrast for unavailable-item text against scheme-determined
/// backgrounds. Lower than the muted floor because inactive components
/// are not required to meet text contrast minimums — but still far above
/// collision (1.0), so an invisible disabled role is refused.
pub const DISABLED_CONTRAST_FLOOR: f64 = 2.0;
/// Minimum contrast for selection foreground against its background.
pub const SELECTION_CONTRAST_FLOOR: f64 = 4.5;
/// Minimum contrast for emphasis and status roles against a declared
/// root background.
pub const EMPHASIS_CONTRAST_FLOOR: f64 = 3.0;

const BODY_ROLES: [Role; 1] = [Role::Text];
const CONTENT_ROLES: [Role; 6] = [
    Role::User,
    Role::Agent,
    Role::Cognition,
    Role::Tool,
    Role::Result,
    Role::Update,
];
const MUTED_ROLES: [Role; 2] = [Role::Muted, Role::Disabled];
const EMPHASIS_ROLES: [Role; 5] = [
    Role::Accent,
    Role::Attention,
    Role::Ok,
    Role::Warning,
    Role::Danger,
];

/// Validates a scheme definition's legibility at one depth.
///
/// Pairings are evaluated only where both sides are scheme-determined —
/// against a declared root background, the `surface` background, or the
/// `selection` background — at reference values. The preserved legacy
/// schemes are exempt (their byte-identical styles include the
/// muted-on-surface collision); every other scheme must pass every
/// pairing. Returns a refusal naming the role pairing at fault.
pub fn validate_color_scheme(
    definition: &ColorSchemeDef,
    depth: ColorDepth,
) -> Result<(), String> {
    if is_legacy_color_scheme(&definition.name) {
        return Ok(());
    }
    let resolved = resolve_color_scheme(definition, depth);
    let root = resolved.background.map(reference_rgb);
    let surface_bg = resolved.styles[Role::Surface.position()]
        .bg
        .map(reference_rgb)
        .ok_or_else(|| {
            format!("scheme {} has no surface background", definition.name)
        })?;
    let selection = resolved.styles[Role::Selection.position()];
    let (selection_fg, selection_bg) = (
        selection.fg.map(reference_rgb).ok_or_else(|| {
            format!("scheme {} has no selection foreground", definition.name)
        })?,
        selection.bg.map(reference_rgb).ok_or_else(|| {
            format!("scheme {} has no selection background", definition.name)
        })?,
    );
    let check = |role: Role,
                 background: (u8, u8, u8),
                 floor: f64,
                 against: &str| {
        let foreground = resolved.styles[role.position()]
            .fg
            .map(reference_rgb)
            .ok_or_else(|| {
                format!(
                    "scheme {} role {} has no foreground",
                    definition.name,
                    role.name()
                )
            })?;
        let ratio = contrast_ratio(foreground, background);
        if ratio < floor {
            return Err(format!(
                "scheme {} role {} contrast {ratio:.2} against {against} is below floor {floor:.1} at {} depth",
                definition.name,
                role.name(),
                depth.name()
            ));
        }
        Ok(())
    };
    if let Some(root) = root {
        for role in BODY_ROLES {
            check(role, root, TEXT_CONTRAST_FLOOR, "root background")?;
        }
        for role in CONTENT_ROLES {
            check(role, root, CONTENT_CONTRAST_FLOOR, "root background")?;
        }
        for role in MUTED_ROLES {
            let floor = if role == Role::Muted {
                MUTED_CONTRAST_FLOOR
            } else {
                DISABLED_CONTRAST_FLOOR
            };
            check(role, root, floor, "root background")?;
        }
        for role in EMPHASIS_ROLES {
            check(role, root, EMPHASIS_CONTRAST_FLOOR, "root background")?;
        }
    }
    for role in MUTED_ROLES {
        let floor = if role == Role::Muted {
            MUTED_CONTRAST_FLOOR
        } else {
            DISABLED_CONTRAST_FLOOR
        };
        check(role, surface_bg, floor, "surface background")?;
    }
    check(
        Role::Selection,
        selection_bg,
        SELECTION_CONTRAST_FLOOR,
        "selection background",
    )?;
    let _ = selection_fg;
    Ok(())
}
