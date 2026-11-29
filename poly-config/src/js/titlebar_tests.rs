//! Parser boundaries for native title bars and the shared maximize action.

use super::test_support::{error_text, expect_config, expect_errors};
use crate::{Color, Key, TitleBarButton, TitleBarButtonPosition, TitleBarMode};
use poly_ipc::Action;

#[test]
fn parses_title_bar_style_rules_and_maximize_bindings() {
    let (config, result) = expect_config(
        "title-bar",
        r##"
        config({general:{title_bar:{
            mode:"negotiated",height:32,font:"sans-serif",font_size:14,
            button_position:"left",buttons:["close","minimize"],
            background:"#123",background_unfocused:"#11223344",
            text:"#abcdef",text_unfocused:"#aabbcc",hover:"#ffffff20",
            pressed:"#00000040",close_hover:"#ff0000"
        }}});
        window_rule({match:{app_id:"test"},title_bar:"forced",title_bar_buttons:[]});
        bind("Mod+M", "toggle-maximized");
        bind("Mod+Shift+M", {toggle_maximized:true});
        bind("Mod+Alt+M", {toggle_maximized:17});
    "##,
    );
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    let bar = &config.general.title_bar;
    assert_eq!(bar.mode, TitleBarMode::Negotiated);
    assert_eq!((bar.height, bar.font_size), (32, 14));
    assert_eq!(bar.button_position, TitleBarButtonPosition::Left);
    assert_eq!(
        bar.buttons,
        vec![TitleBarButton::Close, TitleBarButton::Minimize]
    );
    assert_eq!(bar.background, Color::rgb(0x11, 0x22, 0x33));
    assert_eq!(bar.background_unfocused.a, 0x44);
    assert_eq!(config.window_rules[0].title_bar, Some(TitleBarMode::Forced));
    assert_eq!(config.window_rules[0].title_bar_buttons, Some(vec![]));
    for (name, id) in [
        ("Mod+M", None),
        ("Mod+Shift+M", None),
        ("Mod+Alt+M", Some(17)),
    ] {
        let key = name.parse::<Key>().unwrap();
        assert_eq!(
            config
                .keybinds
                .iter()
                .find(|bind| return bind.key == key)
                .unwrap()
                .action,
            Action::ToggleMaximized { id }
        );
    }
}

#[test]
fn title_bar_numeric_boundaries_and_empty_buttons_are_valid() {
    for (height, size) in [(16, 6), (128, 64)] {
        let (config, _) = expect_config(
            &format!("title-bar-{height}"),
            &format!(
                "config({{general:{{title_bar:{{mode:'on',height:{height},font_size:{size},buttons:[]}}}}}});"
            ),
        );
        assert_eq!(config.general.title_bar.height, height);
        assert!(config.general.title_bar.buttons.is_empty());
    }
}

#[test]
fn invalid_title_bar_settings_report_their_paths() {
    let errors = expect_errors(
        "bad-title-bar",
        r##"
        config({general:{title_bar:{mode:"sometimes",height:15,font_size:65,
        font:" ",button_position:"middle",buttons:["close","close","menu"],text:"red"}}});
        window_rule({title_bar:"invalid",title_bar_buttons:["menu"]});
        bind("Mod+M",{toggle_maximized:-1});
    "##,
    );
    let text = error_text(&errors);
    for field in [
        "mode",
        "height",
        "font_size",
        "font",
        "button_position",
        "buttons",
        "text",
    ] {
        assert!(
            text.contains(&format!("general.title_bar.{field}")),
            "{text}"
        );
    }
    assert!(text.contains("duplicate button"), "{text}");
    assert!(text.contains("unknown button"), "{text}");
    assert!(text.contains("toggle_maximized"), "{text}");
    for (index, settings) in [
        "height:129",
        "height:16.5",
        "font_size:5",
        "buttons:'close'",
        "mode:true",
    ]
    .iter()
    .enumerate()
    {
        expect_errors(
            &format!("bad-title-bar-{index}"),
            &format!("config({{general:{{title_bar:{{{settings}}}}}}});"),
        );
    }
}
