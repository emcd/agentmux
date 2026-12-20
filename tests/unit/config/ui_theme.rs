use std::fs;

use tempfile::TempDir;

use agentmux::configuration::{
    ConfigurationError, ConfigurationRoots, UiConfiguration,
    load_ui_configuration,
};

fn load_bindings(
    body: &str,
) -> Result<Option<UiConfiguration>, ConfigurationError> {
    let temporary = TempDir::new().expect("temporary");
    let root = temporary.path().join("config");
    fs::create_dir_all(&root).expect("create config root");
    fs::write(root.join("ui.toml"), body).expect("write ui.toml");
    load_ui_configuration(&ConfigurationRoots::single(&root))
}

/// A named built-in theme loads through the shared loader without judgment:
/// the loader judges syntax and shape, while the meaning of the name is
/// decided at the consuming edges (TUI launch, intentional pre-flight). This
/// is what keeps one-shot commands that only read neighboring keys from
/// failing on a theme they never consume.
#[test]
fn known_theme_loads_unvalidated() {
    let loaded = load_bindings("color-scheme = \"contrast\"\n")
        .expect("known theme must load")
        .expect("ui.toml declares a theme");
    assert_eq!(loaded.color_scheme.as_deref(), Some("contrast"));
}

/// The former `theme` key is removed, not aliased: it fails as an unknown
/// field naming the supported keys, with no implicit migration.
#[test]
fn former_theme_key_is_diagnosed_not_migrated() {
    let error = load_bindings("theme = \"contrast\"\n")
        .expect_err("the former theme key must be diagnosed");
    let rendered = error.to_string();
    assert!(
        rendered.contains("color-scheme"),
        "diagnostic names the replacement key: {rendered}"
    );
}

/// An unknown theme name loads the same way: the shared loader does not
/// judge it. TUI startup and `check` refuse it instead.
#[test]
fn unknown_theme_loads_unvalidated() {
    let loaded = load_bindings("color-scheme = \"midnight\"\n")
        .expect("unknown color scheme must still load")
        .expect("ui.toml declares a theme");
    assert_eq!(loaded.color_scheme.as_deref(), Some("midnight"));
}

/// An absent theme key selects nothing: the TUI runs its default theme.
#[test]
fn absent_theme_selects_nothing() {
    let loaded = load_bindings(
        "[bindings.compose-message]\n\"ctrl+w\" = \"send-message\"\n",
    )
    .expect("theme-less ui.toml must load")
    .expect("ui.toml declares bindings");
    assert_eq!(loaded.color_scheme, None);
}

/// The consuming-edge validator accepts the built-ins, refuses unknown
/// names with the list, and refuses blank values rather than silently
/// defaulting them.
#[test]
fn theme_validator_accepts_known_rejects_unknown_and_blank() {
    use agentmux::configuration::validated_ui_color_scheme;
    use std::path::Path;

    let path = Path::new("ui.toml");
    for known in ["default", "contrast"] {
        assert!(
            validated_ui_color_scheme(path, known).is_ok(),
            "{known} must validate"
        );
    }
    let error = validated_ui_color_scheme(path, "midnight")
        .expect_err("unknown color scheme must fail validation");
    let rendered = error.to_string();
    for fragment in ["unknown color scheme", "midnight", "default", "contrast"]
    {
        assert!(
            rendered.contains(fragment),
            "error names the fault, value, and built-ins: {rendered}"
        );
    }
    let blank = validated_ui_color_scheme(path, "   ")
        .expect_err("blank theme must fail validation");
    assert!(
        blank.to_string().contains("must name a built-in"),
        "blank theme is a mistake, not a default: {blank:?}"
    );
}
