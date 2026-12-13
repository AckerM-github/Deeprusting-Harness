//! The plugin contract end to end: optional dependencies, config validation,
//! raw services, and fail-fast reporting.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use drust_kernel::{
    Builder, Ctx, KernelError, Mounted, Plugin, PluginFailure, Result, SkippedPlugin,
};

/// A plugin defined entirely by data, so each test states only what it needs.
struct TestPlugin {
    id: &'static str,
    requires: &'static [&'static str],
    optional_requires: &'static [&'static str],
    provides: &'static [&'static str],
    schema: Option<Value>,
    fail: Option<&'static str>,
}

impl TestPlugin {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            requires: &[],
            optional_requires: &[],
            provides: &[],
            schema: None,
            fail: None,
        }
    }

    fn requires(mut self, names: &'static [&'static str]) -> Self {
        self.requires = names;
        self
    }

    fn optional(mut self, names: &'static [&'static str]) -> Self {
        self.optional_requires = names;
        self
    }

    fn provides(mut self, names: &'static [&'static str]) -> Self {
        self.provides = names;
        self
    }

    fn schema(mut self, schema: Value) -> Self {
        self.schema = Some(schema);
        self
    }

    /// Make `apply` fail with a missing-service error naming `service`.
    fn failing(mut self, service: &'static str) -> Self {
        self.fail = Some(service);
        self
    }
}

impl Plugin for TestPlugin {
    fn id(&self) -> &'static str {
        self.id
    }

    fn requires(&self) -> &'static [&'static str] {
        self.requires
    }

    fn optional_requires(&self) -> &'static [&'static str] {
        self.optional_requires
    }

    fn provides(&self) -> &'static [&'static str] {
        self.provides
    }

    fn schema(&self) -> Option<Value> {
        self.schema.clone()
    }

    fn apply(&self, _ctx: &Ctx, _config: &Value) -> Result<()> {
        match self.fail {
            Some(service) => Err(KernelError::MissingService { service }),
            None => Ok(()),
        }
    }
}

fn mount(plugin: TestPlugin) -> Mounted {
    Mounted::bare(plugin)
}

// -- 1. optional requirements: skip instead of fail -------------------------

#[test]
fn missing_optional_requirement_skips_the_plugin_and_records_it() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("core")))
        .mount(mount(TestPlugin::new("cache-user").optional(&["cache"])))
        .build_report();

    let kernel = result.expect("a skipped plugin is not a build failure");
    assert_eq!(kernel.applied(), &["core"]);
    assert_eq!(
        report.skipped,
        vec![SkippedPlugin {
            id: "cache-user",
            missing: vec!["cache"],
        }]
    );
    assert_eq!(kernel.build_report(), &report);
}

#[test]
fn satisfied_optional_requirement_orders_the_provider_first() {
    // Provided service name.
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("consumer").optional(&["cache"])))
        .mount(mount(TestPlugin::new("cache").provides(&["cache"])))
        .build()
        .expect("optional requirement is met");
    assert_eq!(kernel.applied(), &["cache", "consumer"]);
    assert!(kernel.build_report().skipped.is_empty());

    // A plugin id also satisfies an optional requirement.
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("id-user").optional(&["core"])))
        .mount(mount(TestPlugin::new("core")))
        .build()
        .expect("plugin id satisfies the optional requirement");
    assert_eq!(kernel.applied(), &["core", "id-user"]);
}

// -- 2. hard requirements still fail --------------------------------------

#[test]
fn missing_hard_requirement_is_still_an_error() {
    let error = Builder::default()
        .mount(mount(TestPlugin::new("needy").requires(&["ghost"])))
        .build()
        .expect_err("a hard requirement must be mounted");
    match error {
        KernelError::UnknownRequirement { plugin, missing } => {
            assert_eq!(plugin, "needy");
            assert_eq!(missing, "ghost");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn hard_requirement_on_a_skipped_plugin_is_an_error() {
    let error = Builder::default()
        .mount(mount(TestPlugin::new("feeder").optional(&["ghost"])))
        .mount(mount(TestPlugin::new("needy").requires(&["feeder"])))
        .build()
        .expect_err("the provider was skipped, so the requirement is missing");
    match error {
        KernelError::UnknownRequirement { missing, .. } => assert_eq!(missing, "feeder"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn skipping_a_provider_cascades_to_its_optional_dependents() {
    let (result, report) = Builder::default()
        .mount(mount(
            TestPlugin::new("feeder")
                .optional(&["raw-cache"])
                .provides(&["feed"]),
        ))
        .mount(mount(TestPlugin::new("reader").optional(&["feed"])))
        .build_report();

    let kernel = result.expect("everything was skipped, not failed");
    assert!(kernel.applied().is_empty());
    assert_eq!(
        report.skipped,
        vec![
            SkippedPlugin {
                id: "feeder",
                missing: vec!["raw-cache"],
            },
            SkippedPlugin {
                id: "reader",
                missing: vec!["feed"],
            },
        ]
    );
}

#[test]
fn ordering_hints_at_a_skipped_plugin_are_dropped() {
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("core")))
        .mount(mount(TestPlugin::new("skipme").optional(&["ghost"])))
        .mount(mount(TestPlugin::new("after")))
        .order_hint("", "skipme")
        .build()
        .expect("a hint at a mounted-but-skipped plugin must not fail the build");
    assert_eq!(kernel.applied(), &["core", "after"]);
}

// -- 3. schema validation --------------------------------------------------

fn approval_schema() -> Value {
    json!({
        "type": "object",
        "required": ["approval"],
        "properties": {
            "approval": { "enum": ["auto", "manual"] },
            "retries": { "type": "integer", "minimum": 1, "maximum": 5 },
            "tags": { "type": "array" },
            "port": { "type": ["integer", "string"] },
            "a/b": { "type": "string" },
            "nested": {
                "type": "object",
                "properties": { "mode": { "type": "string" } },
                "additionalProperties": false
            }
        },
        "additionalProperties": false
    })
}

fn approval_plugin(config: Value) -> Mounted {
    Mounted::with_config(
        TestPlugin::new("approval").schema(approval_schema()),
        config,
    )
}

fn config_error(config: Value) -> KernelError {
    let (result, _report) = Builder::default()
        .mount(approval_plugin(config))
        .validate_config(true)
        .build_report();
    result.expect_err("the configuration must be rejected")
}

fn config_parts(error: KernelError) -> (String, String, String) {
    match error {
        KernelError::Config {
            plugin,
            pointer,
            message,
        } => (plugin, pointer, message),
        other => panic!("expected a config error, got {other:?}"),
    }
}

#[test]
fn valid_config_passes_validation() {
    let config = json!({
        "approval": "auto",
        "retries": 3,
        "tags": ["fast"],
        "port": "8080",
        "a/b": "escaped",
        "nested": { "mode": "fast" }
    });
    let kernel = Builder::default()
        .mount(approval_plugin(config))
        .validate_config(true)
        .build()
        .expect("the configuration matches the schema");
    assert_eq!(kernel.applied(), &["approval"]);

    // `type` as an array accepts either alternative.
    for port in [json!(8080), json!("8080")] {
        Builder::default()
            .mount(approval_plugin(json!({ "approval": "auto", "port": port })))
            .validate_config(true)
            .build()
            .expect("integer or string port is accepted");
    }

    // An absent config (JSON null) validates as an empty object.
    Builder::default()
        .mount(Mounted::with_config(
            TestPlugin::new("optional-config").schema(json!({ "type": "object" })),
            Value::Null,
        ))
        .validate_config(true)
        .build()
        .expect("a null config is an empty object");
}

#[test]
fn invalid_config_names_the_plugin_and_the_json_pointer() {
    let error = config_error(json!({ "approval": "sometimes" }));
    let text = error.to_string();
    assert!(text.contains("approval"), "{text}");
    assert!(text.contains("/plugins/0/config/approval"), "{text}");
    let (plugin, pointer, message) = config_parts(error);
    assert_eq!(plugin, "approval");
    assert_eq!(pointer, "/plugins/0/config/approval");
    assert!(message.contains("expected one of"), "{message}");

    let (_, pointer, message) = config_parts(config_error(json!({})));
    assert_eq!(pointer, "/plugins/0/config/approval");
    assert_eq!(message, "required property is missing");

    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "surprise": 1
    })));
    assert_eq!(pointer, "/plugins/0/config/surprise");
    assert_eq!(message, "additional properties are not allowed");

    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "nested": { "mode": "fast", "extra": 1 }
    })));
    assert_eq!(pointer, "/plugins/0/config/nested/extra");
    assert_eq!(message, "additional properties are not allowed");
}

#[test]
fn schema_type_enum_and_range_violations_are_reported() {
    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "tags": "not-an-array"
    })));
    assert_eq!(pointer, "/plugins/0/config/tags");
    assert!(message.contains("expected type array"), "{message}");

    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "retries": 0
    })));
    assert_eq!(pointer, "/plugins/0/config/retries");
    assert!(message.contains("greater than or equal to 1"), "{message}");

    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "retries": 9
    })));
    assert_eq!(pointer, "/plugins/0/config/retries");
    assert!(message.contains("less than or equal to 5"), "{message}");

    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "port": true
    })));
    assert_eq!(pointer, "/plugins/0/config/port");
    assert!(message.contains("integer or string"), "{message}");
}

#[test]
fn json_pointer_escapes_slashes_in_property_names() {
    let (_, pointer, message) = config_parts(config_error(json!({
        "approval": "auto",
        "a/b": 1
    })));
    assert_eq!(pointer, "/plugins/0/config/a~1b");
    assert!(message.contains("expected type string"), "{message}");
}

#[test]
fn config_pointer_counts_the_mount_position() {
    let (result, _report) = Builder::default()
        .mount(mount(TestPlugin::new("first")))
        .mount(approval_plugin(json!({ "approval": "sometimes" })))
        .validate_config(true)
        .build_report();
    match result.expect_err("second plugin is invalid") {
        KernelError::Config { pointer, .. } => {
            assert_eq!(pointer, "/plugins/1/config/approval");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn validation_is_off_by_default() {
    let kernel = Builder::default()
        .mount(approval_plugin(json!({ "approval": "sometimes" })))
        .build()
        .expect("without validate_config, schemas are advisory");
    assert_eq!(kernel.applied(), &["approval"]);
}

// -- 4. raw services -------------------------------------------------------

struct RawMarker(u32);

struct RawProvider;

impl Plugin for RawProvider {
    fn id(&self) -> &'static str {
        "raw-provider"
    }

    fn provides(&self) -> &'static [&'static str] {
        &["greeting"]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
        ctx.provide_raw("greeting", json!({ "text": "hi", "count": 1 }));
        ctx.provide(RawMarker(7));
        Ok(())
    }
}

struct RawConsumer {
    seen: Arc<Mutex<Option<Value>>>,
}

impl Plugin for RawConsumer {
    fn id(&self) -> &'static str {
        "raw-consumer"
    }

    fn optional_requires(&self) -> &'static [&'static str] {
        &["greeting"]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
        let marker = ctx.require::<RawMarker>()?;
        assert_eq!(marker.0, 7, "typed and raw services coexist");
        let mut value = ctx.get_raw("greeting").expect("provider ran first");
        // Cloning out of the table: mutating the copy must not change it.
        value["count"] = json!(99);
        assert_eq!(
            ctx.get_raw("greeting"),
            Some(json!({ "text": "hi", "count": 1 }))
        );
        *self.seen.lock().expect("lock") = Some(value);
        Ok(())
    }
}

#[test]
fn raw_services_round_trip_and_coexist_with_typed_services() {
    let seen = Arc::new(Mutex::new(None));
    let kernel = Builder::default()
        .mount(Mounted::bare(RawConsumer { seen: seen.clone() }))
        .mount(Mounted::bare(RawProvider))
        .build()
        .expect("the provider satisfies the consumer's optional requirement");

    assert_eq!(kernel.applied(), &["raw-provider", "raw-consumer"]);
    assert_eq!(
        *seen.lock().expect("lock"),
        Some(json!({ "text": "hi", "count": 99 }))
    );
    assert_eq!(
        kernel.services().get_raw("greeting"),
        Some(json!({ "text": "hi", "count": 1 }))
    );
    assert_eq!(kernel.services().raw_names(), vec!["greeting".to_string()]);
    assert_eq!(kernel.get::<RawMarker>().map(|marker| marker.0), Some(7));
    assert_eq!(kernel.ctx("late").get_raw("missing"), None);
}

// -- 5./6. fail-fast reporting -------------------------------------------

#[test]
fn fail_fast_false_continues_after_a_failure() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("first")))
        .mount(mount(TestPlugin::new("broken").failing("boom")))
        .mount(mount(TestPlugin::new("last")))
        .fail_fast(false)
        .build_report();

    let kernel = result.expect("some plugins applied");
    assert_eq!(kernel.applied(), &["first", "last"]);
    assert_eq!(
        report.failed,
        vec![PluginFailure {
            id: "broken",
            error: "service boom is not registered".to_string(),
        }]
    );
    assert_eq!(kernel.build_report(), &report);
}

#[test]
fn fail_fast_false_errors_only_when_nothing_applies() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("one").failing("a")))
        .mount(mount(TestPlugin::new("two").failing("b")))
        .fail_fast(false)
        .build_report();

    let error = result.expect_err("no plugin applied");
    match error {
        KernelError::NothingApplied { failed, skipped } => {
            assert_eq!(failed, 2);
            assert_eq!(skipped, 0);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(report.applied.is_empty());
    assert_eq!(report.failed.len(), 2);
}

#[test]
fn fail_fast_true_stops_at_the_first_failure() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("first")))
        .mount(mount(TestPlugin::new("broken").failing("boom")))
        .mount(mount(TestPlugin::new("last")))
        .build_report();

    match result.expect_err("fail_fast aborts the build") {
        KernelError::Apply { id, .. } => assert_eq!(id, "broken"),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(report.applied, vec!["first"]);
    assert!(report.failed.is_empty());
}
