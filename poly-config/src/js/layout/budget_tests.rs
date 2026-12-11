//! Budget regressions for JavaScript invoked implicitly by the bridge.

use super::*;
use crate::js::test_support::{error_text, expect_config, layout_context, layout_entry, load_text};

fn assert_timeout(result: Result<impl fmt::Debug, LayoutError>) {
    let error = result.unwrap_err();
    assert!(error.message.contains("ran too long"), "{error}");
}

#[test]
fn arrange_result_getters_and_proxy_traps_are_bounded() {
    for (name, expression) in [
        ("entry", "({ get 1() { while (true) {} } })"),
        ("coordinate", "({ 1: { get x() { while (true) {} } } })"),
        ("hidden", "({ 1: { get hidden() { while (true) {} } } })"),
        ("keys", "new Proxy({}, { ownKeys() { while (true) {} } })"),
        (
            "descriptor",
            "new Proxy({1: {}}, { getOwnPropertyDescriptor() { while (true) {} } })",
        ),
        ("value", "new Proxy({1: {}}, { get() { while (true) {} } })"),
    ] {
        let (_, loaded) = expect_config(
            &format!("budget-result-{name}"),
            &format!(r#"layout("bad", ctx => {expression}); layout("good", ctx => ({{}}));"#),
        );
        let programs = loaded.layout_programs.as_ref().unwrap();
        assert_timeout(programs.arrange("bad", &layout_context()));
        assert!(
            programs
                .arrange("good", &layout_context())
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn action_effect_getters_and_array_entries_are_bounded() {
    for (name, expression) in [
        ("focus", "({ get focus() { while (true) {} } })"),
        (
            "order",
            "({order: Object.defineProperty([], '0', {get() { while (true) {} }})})",
        ),
    ] {
        let (_, loaded) = expect_config(
            &format!("budget-effects-{name}"),
            &format!(
                r#"layout("test", {{ arrange: ctx => ({{}}), actions: {{ bad: ctx => {expression} }} }});"#
            ),
        );
        let programs = loaded.layout_programs.as_ref().unwrap();
        assert_timeout(programs.invoke_action("test", "bad", &layout_context(), &[]));
        assert!(
            programs
                .arrange("test", &layout_context())
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn context_setters_are_bounded_for_arrange_action_and_insert() {
    for operation in ["arrange", "action", "insert"] {
        let (_, loaded) = expect_config(
            &format!("budget-context-{operation}"),
            r#"
            layout("test", {
                setup: ctx => Object.defineProperty(Object.prototype, "windows", {
                    configurable: true,
                    set(value) { delete Object.prototype.windows; while (true) {} },
                }),
                arrange: ctx => ({}),
                actions: { noop: ctx => ({}) },
                insert: (ctx, window) => 1,
            });
            "#,
        );
        let programs = loaded.layout_programs.as_ref().unwrap();
        let context = layout_context();
        match operation {
            "arrange" => assert_timeout(programs.arrange("test", &context)),
            "action" => assert_timeout(programs.invoke_action("test", "noop", &context, &[])),
            "insert" => assert_timeout(programs.insert("test", &context, &layout_entry())),
            _ => unreachable!(),
        }
        assert!(programs.arrange("test", &context).unwrap().is_empty());
    }
}

#[test]
fn exception_accessors_are_bounded_and_the_runtime_recovers() {
    for field in ["name", "message", "stack"] {
        let (_, loaded) = expect_config(
            &format!("budget-exception-{field}"),
            &format!(
                r#"
            layout("bad", ctx => {{
                const error = new Error("bad");
                Object.defineProperty(error, "{field}", {{ get() {{ while (true) {{}} }} }});
                throw error;
            }});
            layout("good", ctx => ({{}}));
            "#
            ),
        );
        let programs = loaded.layout_programs.as_ref().unwrap();
        assert_timeout(programs.arrange("bad", &layout_context()));
        assert!(
            programs
                .arrange("good", &layout_context())
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn layout_definition_getters_and_proxy_traps_are_bounded() {
    for (name, definition) in [
        (
            "kind",
            "({ get kind() { while (true) {} }, arrange: ctx => ({}) })",
        ),
        ("arrange", "({ get arrange() { while (true) {} } })"),
        (
            "actions",
            "({arrange: ctx => ({}), actions: { get bad() { while (true) {} } }})",
        ),
        (
            "keybinds",
            "({arrange: ctx => ({}), get keybinds() { while (true) {} }})",
        ),
        ("keys", "new Proxy({}, { ownKeys() { while (true) {} } })"),
        (
            "setup",
            "({arrange: ctx => ({}), setup: ctx => { while (true) {} }})",
        ),
    ] {
        let loaded = load_text(
            &format!("budget-definition-{name}"),
            &format!(r#"layout("bad", {definition});"#),
        );
        let error = error_text(&loaded.config.unwrap_err());
        assert!(error.contains("ran too long"), "{name}: {error}");
        assert!(loaded.layout_programs.is_none());
    }
}

#[test]
fn configuration_exception_accessors_are_bounded() {
    let loaded = load_text(
        "budget-config-exception",
        r#"
        const error = new Error("bad");
        Object.defineProperty(error, "name", { get() { while (true) {} } });
        throw error;
        "#,
    );
    assert!(error_text(&loaded.config.unwrap_err()).contains("ran too long"));
}

#[test]
fn setup_context_and_exception_accessors_are_bounded() {
    for (name, source) in [
        (
            "context",
            r#"
            layout("bad", { arrange: ctx => ({}), setup: ctx => {} });
            Object.defineProperty(Object.prototype, "gap", { set(value) { while (true) {} } });
            void 0;
        "#,
        ),
        (
            "exception",
            r#"
            layout("bad", {
                arrange: ctx => ({}),
                setup: ctx => {
                    const error = new Error("bad");
                    Object.defineProperty(error, "message", { get() { while (true) {} } });
                    throw error;
                },
            });
        "#,
        ),
    ] {
        let loaded = load_text(&format!("budget-setup-{name}"), source);
        let error = error_text(&loaded.config.unwrap_err());
        assert!(error.contains("layout setup failed"), "{error}");
        assert!(error.contains("ran too long"), "{error}");
    }
}

#[test]
fn a_successful_result_cannot_hide_an_expired_budget() {
    let (_, loaded) = expect_config("budget-swallowed", r#"layout("test", ctx => ({}));"#);
    let programs = loaded.layout_programs.as_ref().unwrap();
    let _outer = programs.budget.enter(Duration::ZERO);
    programs.context.with(|ctx| {
        assert_timeout(with_budget(&programs.budget, &ctx, || return Ok(())));
    });
}
