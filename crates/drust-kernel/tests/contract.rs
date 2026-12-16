//! 插件契约的端到端测试。
//!
//! 覆盖可选依赖缺失时的降级应用与报告、配置 schema 校验（含 JSON Pointer 与
//! 转义）、裸服务/具名富类型服务与类型化服务共存、按行 critical 的失败隔离，
//! 以及 fail-fast 开关对构建报告的影响。

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use drust_kernel::{
    Builder, Ctx, KernelError, MissingOptional, Mounted, Plugin, PluginFailure, Result, ServiceKey,
};

struct CacheSvc;
struct OtherCacheSvc;
struct FeedSvc;
struct RawCacheSvc;
struct GhostSvc;
struct GreetingSvc;
struct CounterSvc;

const CACHE: ServiceKey = ServiceKey::of::<CacheSvc>("cache");
const OTHER_CACHE: ServiceKey = ServiceKey::of::<OtherCacheSvc>("cache");
const FEED: ServiceKey = ServiceKey::of::<FeedSvc>("feed");
const RAW_CACHE: ServiceKey = ServiceKey::of::<RawCacheSvc>("raw-cache");
const GHOST: ServiceKey = ServiceKey::of::<GhostSvc>("ghost");
const GREETING: ServiceKey = ServiceKey::of::<GreetingSvc>("greeting");
const COUNTER: ServiceKey = ServiceKey::of::<CounterSvc>("counter");
const CACHE_KEYS: &[ServiceKey] = &[CACHE];
const OTHER_CACHE_KEYS: &[ServiceKey] = &[OTHER_CACHE];
const FEED_KEYS: &[ServiceKey] = &[FEED];
const RAW_CACHE_KEYS: &[ServiceKey] = &[RAW_CACHE];
const GHOST_KEYS: &[ServiceKey] = &[GHOST];
const GREETING_KEYS: &[ServiceKey] = &[GREETING];
const COUNTER_KEYS: &[ServiceKey] = &[COUNTER];
/// 同一类型使用一个不同名字的别名；身份应按 TypeId 相同。
const ALIAS_CACHE_KEYS: &[ServiceKey] = &[ServiceKey::of::<CacheSvc>("cache-alias")];

/// 完全由数据定义的测试插件，每个测试只需描述自己关心的字段。
struct TestPlugin {
    id: &'static str,
    requires: &'static [ServiceKey],
    optional_requires: &'static [ServiceKey],
    provides: &'static [ServiceKey],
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

    fn requires(mut self, names: &'static [ServiceKey]) -> Self {
        self.requires = names;
        self
    }

    fn optional(mut self, names: &'static [ServiceKey]) -> Self {
        self.optional_requires = names;
        self
    }

    fn provides(mut self, names: &'static [ServiceKey]) -> Self {
        self.provides = names;
        self
    }

    fn schema(mut self, schema: Value) -> Self {
        self.schema = Some(schema);
        self
    }

    /// 让 `apply` 返回一个以 `service` 命名的缺失服务错误。
    fn failing(mut self, service: &'static str) -> Self {
        self.fail = Some(service);
        self
    }
}

impl Plugin for TestPlugin {
    fn id(&self) -> &'static str {
        self.id
    }

    fn requires(&self) -> &'static [ServiceKey] {
        self.requires
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        self.optional_requires
    }

    fn provides(&self) -> &'static [ServiceKey] {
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

// -- 1. 可选依赖：照常应用，只记录缺失 -------------------------------------

#[test]
fn missing_optional_requirement_applies_the_plugin_and_records_it() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("core")))
        .mount(mount(TestPlugin::new("cache-user").optional(CACHE_KEYS)))
        .build_report();

    // 可选依赖缺失不是跳过、更不是失败：插件照常 apply，自行降级。
    let kernel = result.expect("a missing optional dependency is not a build failure");
    assert_eq!(kernel.applied(), &["core", "cache-user"]);
    assert_eq!(
        report.missing_optional,
        vec![MissingOptional {
            id: "cache-user",
            missing: vec!["cache"],
        }]
    );
    assert!(report.skipped.is_empty(), "kernel no longer skips plugins");
    assert_eq!(kernel.build_report(), &report);
}

#[test]
fn satisfied_optional_requirement_orders_the_provider_first() {
    // Provided service name.
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("consumer").optional(CACHE_KEYS)))
        .mount(mount(TestPlugin::new("cache").provides(CACHE_KEYS)))
        .build()
        .expect("optional requirement is met");
    assert_eq!(kernel.applied(), &["cache", "consumer"]);
    assert!(kernel.build_report().skipped.is_empty());
    assert!(kernel.build_report().missing_optional.is_empty());

    // 同一个服务类型换一个诊断名字仍然是同一个契约，依赖按 TypeId 满足。
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("alias-user").optional(CACHE_KEYS)))
        .mount(mount(TestPlugin::new("cache").provides(ALIAS_CACHE_KEYS)))
        .build()
        .expect("the same service type satisfies the requirement regardless of its display name");
    assert_eq!(kernel.applied(), &["cache", "alias-user"]);
    assert!(kernel.build_report().missing_optional.is_empty());
}

#[test]
fn same_display_name_with_different_types_is_not_the_same_service() {
    let (result, report) = Builder::default()
        .mount(mount(
            TestPlugin::new("consumer").optional(OTHER_CACHE_KEYS),
        ))
        .mount(mount(TestPlugin::new("cache").provides(CACHE_KEYS)))
        .build_report();
    let kernel = result.expect("missing optional dependencies never fail the build");
    assert_eq!(kernel.applied(), &["consumer", "cache"]);
    assert_eq!(
        report.missing_optional,
        vec![MissingOptional {
            id: "consumer",
            missing: vec!["cache"],
        }]
    );
}

#[test]
fn duplicate_providers_of_one_service_are_rejected() {
    let error = Builder::default()
        .mount(mount(TestPlugin::new("one").provides(CACHE_KEYS)))
        .mount(mount(TestPlugin::new("two").provides(CACHE_KEYS)))
        .build()
        .expect_err("two providers of one service are ambiguous");
    match error {
        KernelError::DuplicateService { service, providers } => {
            assert_eq!(service, "cache");
            assert_eq!(providers, vec!["one".to_string(), "two".to_string()]);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn plugin_contracts_expose_typed_keys() {
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("provider").provides(CACHE_KEYS)))
        .mount(mount(
            TestPlugin::new("consumer")
                .requires(CACHE_KEYS)
                .optional(GHOST_KEYS),
        ))
        .build()
        .expect("kernel builds");
    let contracts = kernel.plugin_contracts();
    assert_eq!(contracts.len(), 2);
    assert_eq!(contracts[0].id, "provider");
    assert_eq!(contracts[0].provides, CACHE_KEYS);
    assert_eq!(contracts[1].id, "consumer");
    assert_eq!(contracts[1].requires, CACHE_KEYS);
    assert_eq!(contracts[1].optional_requires, GHOST_KEYS);
    assert!(contracts[1].provides.is_empty());
}

// -- 2. 硬性依赖缺失仍然报错 -------------------------------------------

#[test]
fn missing_hard_requirement_is_still_an_error() {
    let error = Builder::default()
        .mount(mount(TestPlugin::new("needy").requires(GHOST_KEYS)))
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
fn a_missing_optional_dependency_does_not_break_hard_dependents() {
    // 旧语义里 feeder 会被跳过，needy 的硬依赖因此消失；新语义里 feeder 照常
    // apply，硬依赖始终满足。
    let kernel = Builder::default()
        .mount(mount(
            TestPlugin::new("feeder")
                .optional(GHOST_KEYS)
                .provides(FEED_KEYS),
        ))
        .mount(mount(TestPlugin::new("needy").requires(FEED_KEYS)))
        .build()
        .expect("the feeder still applies, so the hard requirement is met");
    assert_eq!(kernel.applied(), &["feeder", "needy"]);
    assert_eq!(
        kernel.build_report().missing_optional,
        vec![MissingOptional {
            id: "feeder",
            missing: vec!["ghost"],
        }]
    );
}

#[test]
fn missing_optional_dependencies_are_reported_per_plugin() {
    let (result, report) = Builder::default()
        .mount(mount(
            TestPlugin::new("feeder")
                .optional(RAW_CACHE_KEYS)
                .provides(FEED_KEYS),
        ))
        .mount(mount(TestPlugin::new("reader").optional(FEED_KEYS)))
        .build_report();

    let kernel = result.expect("optional dependencies never fail the build");
    assert_eq!(kernel.applied(), &["feeder", "reader"]);
    assert_eq!(
        report.missing_optional,
        vec![
            MissingOptional {
                id: "feeder",
                missing: vec!["raw-cache"],
            },
            // reader 的 feed 由 feeder 的 provides 声明，所以并不缺失。
        ]
    );
    assert!(report.skipped.is_empty());
}

#[test]
fn ordering_hints_still_apply_when_an_optional_dependency_is_missing() {
    let kernel = Builder::default()
        .mount(mount(TestPlugin::new("core")))
        .mount(mount(TestPlugin::new("skipme").optional(GHOST_KEYS)))
        .mount(mount(TestPlugin::new("after")))
        .order_hint("", "skipme")
        .build()
        .expect("the plugin is applied, so its ordering hint is enforced");
    assert_eq!(kernel.applied(), &["core", "skipme", "after"]);
}

// -- 3. schema 配置校验 -------------------------------------------------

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
fn validation_is_on_by_default() {
    // 默认开启：真实装配路径（presets/runtime）不必显式打开，坏配置在 apply 前
    // 就以带 pointer 的 Config 错误暴露。
    let error = Builder::default()
        .mount(approval_plugin(json!({ "approval": "sometimes" })))
        .build()
        .expect_err("validation runs by default");
    match error {
        KernelError::Config {
            plugin, pointer, ..
        } => {
            assert_eq!(plugin, "approval");
            assert_eq!(pointer, "/plugins/0/config/approval");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // 显式关闭后 schema 退化为建议。
    let kernel = Builder::default()
        .mount(approval_plugin(json!({ "approval": "sometimes" })))
        .validate_config(false)
        .build()
        .expect("without validate_config, schemas are advisory");
    assert_eq!(kernel.applied(), &["approval"]);
}

// -- 4. 裸服务（字符串 key 的 JSON 服务）----------------------------------

struct RawMarker(u32);

struct RawProvider;

impl Plugin for RawProvider {
    fn id(&self) -> &'static str {
        "raw-provider"
    }

    fn provides(&self) -> &'static [ServiceKey] {
        GREETING_KEYS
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

    fn optional_requires(&self) -> &'static [ServiceKey] {
        GREETING_KEYS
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

// -- 4b. 具名富类型服务（Any 通道）--------------------------------------

/// 提供方与消费方共享的计数对象；不需要从某个 crate 导出给另一方，双方只约定
/// 字符串名字。
struct Counter(std::sync::Mutex<u32>);

struct AnyProvider;

impl Plugin for AnyProvider {
    fn id(&self) -> &'static str {
        "any-provider"
    }

    fn provides(&self) -> &'static [ServiceKey] {
        COUNTER_KEYS
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
        ctx.provide_any("counter", Arc::new(Counter(std::sync::Mutex::new(41))));
        Ok(())
    }
}

struct AnyConsumer {
    seen: Arc<Mutex<Option<u32>>>,
}

impl Plugin for AnyConsumer {
    fn id(&self) -> &'static str {
        "any-consumer"
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        COUNTER_KEYS
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
        // 没有导出类型也一样能取回 Arc：按约定名字 + downcast。
        let counter = ctx
            .get_any::<Counter>("counter")
            .expect("provider ran first");
        let mut value = counter.0.lock().expect("lock");
        *value += 1;
        *self.seen.lock().expect("lock") = Some(*value);
        // 名字存在但类型不符时返回 None，不 panic。
        assert!(ctx.get_any::<RawMarker>("counter").is_none());
        assert!(ctx.get_any::<Counter>("missing").is_none());
        Ok(())
    }
}

#[test]
fn named_any_services_are_shared_without_exporting_the_type() {
    let seen = Arc::new(Mutex::new(None));
    let kernel = Builder::default()
        .mount(Mounted::bare(AnyConsumer { seen: seen.clone() }))
        .mount(Mounted::bare(AnyProvider))
        .build()
        .expect("the provider satisfies the consumer's optional requirement");

    assert_eq!(kernel.applied(), &["any-provider", "any-consumer"]);
    assert_eq!(*seen.lock().expect("lock"), Some(42));
    assert_eq!(kernel.services().any_names(), vec!["counter"]);
    let counter = kernel
        .services()
        .get_any::<Counter>("counter")
        .expect("the shared counter survives the build");
    assert_eq!(*counter.0.lock().expect("lock"), 42);
}

// -- 5./6. fail-fast、按行 critical 与构建报告 ---------------------------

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
fn a_critical_row_aborts_even_with_fail_fast_false() {
    let (result, report) = Builder::default()
        .mount(mount(TestPlugin::new("first")))
        .mount_critical(mount(TestPlugin::new("critical").failing("boom")), true)
        .mount(mount(TestPlugin::new("last")))
        .fail_fast(false)
        .build_report();

    match result.expect_err("critical rows always abort the build") {
        KernelError::Apply { id, .. } => assert_eq!(id, "critical"),
        other => panic!("unexpected error: {other:?}"),
    }
    // 失败的关键行之前应用过的插件记录在报告里，之后的插件没跑。
    assert_eq!(report.applied, vec!["first"]);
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

/// 插件 apply 以同 id 的 `KernelError::Apply` 携带结构化 source 时，kernel 保留
/// 该 source，而不是把它字符串化；调用方（如 runtime）可据此还原原始错误类型。
#[test]
fn a_structured_apply_error_with_the_plugin_id_keeps_its_source() {
    #[derive(Debug)]
    struct Structured;
    impl std::fmt::Display for Structured {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("structured failure")
        }
    }
    impl std::error::Error for Structured {}

    struct StructuredFailure;
    impl Plugin for StructuredFailure {
        fn id(&self) -> &'static str {
            "structured"
        }
        fn apply(&self, _ctx: &Ctx, _config: &Value) -> Result<()> {
            Err(KernelError::Apply {
                id: "structured".to_string(),
                source: Box::new(Structured),
            })
        }
    }

    let error = Builder::default()
        .mount(Mounted::bare(StructuredFailure))
        .build()
        .expect_err("the structured failure must abort the build");
    match error {
        KernelError::Apply { id, source } => {
            assert_eq!(id, "structured");
            assert!(
                source.downcast::<Structured>().is_ok(),
                "the original source must be preserved"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }
}
