use super::*;

fn style_of(foreground: Option<Color>, background: Option<Color>) -> Style {
    let mut style = Style::default();
    if let Some(color) = foreground {
        style = style.fg(color);
    }
    if let Some(color) = background {
        style = style.bg(color);
    }
    style
}

#[test]
fn vocabulary_round_trips() {
    for role in Role::ALL {
        assert_eq!(Role::from_name(role.name()), Some(role));
        assert_eq!(Role::ALL[role.position()], role);
    }
    assert_eq!(Role::from_name("not-a-role"), None);
}

#[test]
fn legacy_schemes_are_byte_identical_at_every_depth() {
    let default_cases = [
        (Role::Accent, Some(Color::Cyan), None),
        (Role::Attention, Some(Color::Yellow), None),
        (Role::Muted, Some(Color::DarkGray), None),
        (Role::Disabled, Some(Color::DarkGray), None),
        (Role::Text, Some(Color::White), None),
        (Role::Surface, None, Some(Color::DarkGray)),
        (Role::Selection, Some(Color::White), Some(Color::Blue)),
        (Role::Ok, Some(Color::Green), None),
        (Role::Warning, Some(Color::Yellow), None),
        (Role::Danger, Some(Color::Red), None),
        (Role::User, Some(Color::Green), None),
        (Role::Agent, Some(Color::Cyan), None),
        (Role::Cognition, Some(Color::Yellow), None),
        (Role::Tool, Some(Color::Magenta), None),
        (Role::Result, Some(Color::Blue), None),
        (Role::Update, Some(Color::White), None),
    ];
    let contrast_cases = [
        (Role::Accent, Some(Color::LightCyan), None),
        (Role::Attention, Some(Color::LightYellow), None),
        (Role::Muted, Some(Color::Gray), None),
        (Role::Disabled, Some(Color::DarkGray), None),
        (Role::Text, Some(Color::White), None),
        (Role::Surface, None, Some(Color::Black)),
        (Role::Selection, Some(Color::Black), Some(Color::LightBlue)),
        (Role::Ok, Some(Color::LightGreen), None),
        (Role::Warning, Some(Color::LightYellow), None),
        (Role::Danger, Some(Color::LightRed), None),
        (Role::User, Some(Color::LightGreen), None),
        (Role::Agent, Some(Color::LightCyan), None),
        (Role::Cognition, Some(Color::LightYellow), None),
        (Role::Tool, Some(Color::LightMagenta), None),
        (Role::Result, Some(Color::LightBlue), None),
        (Role::Update, Some(Color::White), None),
    ];
    for depth in ColorDepth::ALL {
        let default = resolve_color_scheme(
            color_scheme_def("default").expect("default is built in"),
            depth,
        );
        assert_eq!(default.background(), None);
        for (role, foreground, background) in default_cases {
            assert_eq!(
                default.style(role),
                style_of(foreground, background),
                "default role {} at {}",
                role.name(),
                depth.name()
            );
        }
        let contrast = resolve_color_scheme(
            color_scheme_def("contrast").expect("contrast is built in"),
            depth,
        );
        assert_eq!(contrast.background(), None);
        for (role, foreground, background) in contrast_cases {
            assert_eq!(
                contrast.style(role),
                style_of(foreground, background),
                "contrast role {} at {}",
                role.name(),
                depth.name()
            );
        }
    }
}

#[test]
fn quantization_pins_exact_outputs_at_all_depths() {
    let vectors = [
        ("#ff0000", (255, 0, 0), 196, Color::Red),
        ("#00ff00", (0, 255, 0), 46, Color::Green),
        ("#0000ff", (0, 0, 255), 21, Color::Blue),
        ("#ffffff", (255, 255, 255), 15, Color::White),
        ("#000000", (0, 0, 0), 0, Color::Black),
        ("#808080", (128, 128, 128), 244, Color::Gray),
        ("#00ffff", (0, 255, 255), 51, Color::LightCyan),
        ("#ffff00", (255, 255, 0), 226, Color::LightYellow),
        ("#ff00ff", (255, 0, 255), 201, Color::LightMagenta),
        ("#ff5252", (255, 82, 82), 9, Color::LightRed),
        ("#ffd700", (255, 215, 0), 220, Color::LightYellow),
        ("#4fc3f7", (79, 195, 247), 75, Color::LightCyan),
    ];
    for (hex, rgb, index256, named16) in vectors {
        assert_eq!(parse_hex(hex), Some(rgb), "{hex} parses");
        assert_eq!(nearest_256(rgb), index256, "{hex} at 256");
        assert_eq!(nearest_named_color(rgb), named16, "{hex} at 16");
        assert_eq!(reference_rgb(Color::Rgb(rgb.0, rgb.1, rgb.2)), rgb);
    }
}

#[test]
fn parsing_refuses_incomplete_and_noncanonical_artifacts() {
    let complete = {
        let mut roles = String::new();
        for role in Role::ALL {
            match role {
                Role::Surface => {
                    roles.push_str("surface = { bg = \"black\" }\n")
                },
                Role::Selection => {
                    roles.push_str(
                        "selection = { fg = \"white\", bg = \"blue\" }\n",
                    );
                },
                _ => roles.push_str(&format!("{} = \"white\"\n", role.name())),
            }
        }
        format!("name = \"test-scheme\"\n\n[roles]\n{roles}")
    };
    assert!(parse_color_scheme(&complete).is_ok());

    let missing_role = complete.replace("accent = \"white\"\n", "");
    assert!(parse_color_scheme(&missing_role).is_err());

    let unknown_role = format!("{complete}bogus-role = \"white\"\n");
    assert!(parse_color_scheme(&unknown_role).is_err());

    let uppercase_hex = complete.replacen("\"white\"", "\"#FFFFFF\"", 1);
    assert!(parse_color_scheme(&uppercase_hex).is_err());

    let unknown_alias = complete.replacen("\"white\"", "\"chartreuse\"", 1);
    assert!(parse_color_scheme(&unknown_alias).is_err());

    // A hex primary without a root background is refused.
    let hex_no_background = complete.replacen("\"white\"", "\"#ffffff\"", 1);
    assert!(parse_color_scheme(&hex_no_background).is_err());

    // Surface carrying a foreground is refused.
    let bad_surface = complete
        .replace("{ bg = \"black\" }", "{ fg = \"white\", bg = \"black\" }");
    assert!(parse_color_scheme(&bad_surface).is_err());

    // Selection missing its background channel is refused.
    let bad_selection =
        complete.replace("{ fg = \"white\", bg = \"blue\" }", "\"white\"");
    assert!(parse_color_scheme(&bad_selection).is_err());
}

#[test]
fn legibility_refuses_a_new_scheme_colliding_muted_with_surface() {
    let mut roles = String::new();
    for role in Role::ALL {
        match role {
            Role::Surface => {
                roles.push_str("surface = { bg = \"#808080\" }\n")
            },
            Role::Selection => {
                roles.push_str(
                    "selection = { fg = \"#000000\", bg = \"#ffffff\" }\n",
                );
            },
            Role::Muted => roles.push_str("muted = \"#808080\"\n"),
            _ => roles.push_str(&format!("{} = \"#ffffff\"\n", role.name())),
        }
    }
    let text = format!(
        "name = \"collision-scheme\"\nbackground = \"#000000\"\n\n[roles]\n{roles}"
    );
    let definition = parse_color_scheme(&text).expect("artifacts parse");
    let refusal = validate_color_scheme(&definition, ColorDepth::TrueColor)
        .expect_err("refused");
    assert!(
        refusal.contains("muted"),
        "refusal names the pairing: {refusal}"
    );
}

#[test]
fn shipped_schemes_pass_legibility_at_every_depth() {
    for definition in shipped_color_schemes() {
        for depth in ColorDepth::ALL {
            validate_color_scheme(definition, depth).unwrap_or_else(
                |refusal| {
                    panic!(
                        "scheme {} at {}: {refusal}",
                        definition.name(),
                        depth.name()
                    )
                },
            );
        }
    }
}

#[test]
fn depth_decision_is_conservative() {
    assert_eq!(
        ColorDepth::from_env_values(Some("truecolor"), None),
        ColorDepth::TrueColor
    );
    assert_eq!(
        ColorDepth::from_env_values(Some("24bit"), Some("xterm")),
        ColorDepth::TrueColor
    );
    assert_eq!(
        ColorDepth::from_env_values(None, Some("xterm-256color")),
        ColorDepth::Color256
    );
    assert_eq!(
        ColorDepth::from_env_values(Some(""), Some("screen")),
        ColorDepth::Color16
    );
    assert_eq!(ColorDepth::from_env_values(None, None), ColorDepth::Color16);
}
