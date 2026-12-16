//! 上下文策略合并为 runtime-policy：一插件多服务，行配置开关可单独停用能力。

use std::sync::Arc;

use drust_agent::{ApprovalPolicy, CompactionPolicy, NoUser, PrunePolicy, TitlePolicy};
use drust_kernel::{Kernel, Mounted};
use drust_runtime::{
    ApprovalPlugin, ApprovalService, AskerService, AutoTitleService, CompactionService,
    PolicyPlugin, PruneService, SandboxPlugin, SandboxService,
};

/// 每个策略插件单独挂载时都能提供自己的类型化服务，且互不依赖。
#[test]
fn every_policy_service_is_an_independent_plugin() {
    let kernel = Kernel::builder()
        .mount(Mounted::bare(ApprovalPlugin::new(ApprovalService {
            policy: ApprovalPolicy::Deny,
        })))
        .build()
        .expect("approval plugin mounts alone");
    assert!(matches!(
        kernel
            .get::<ApprovalService>()
            .expect("approval service")
            .policy,
        ApprovalPolicy::Deny
    ));
    drop(kernel);

    let kernel = Kernel::builder()
        .mount(Mounted::bare(SandboxPlugin::new(SandboxService {
            sandbox: None,
        })))
        .build()
        .expect("sandbox plugin mounts alone");
    assert!(kernel
        .get::<SandboxService>()
        .expect("sandbox service")
        .sandbox
        .is_none());
    drop(kernel);

    // 一个插件提供四种服务；只挂载一次即可全部取到。
    let kernel = Kernel::builder()
        .mount(Mounted::bare(PolicyPlugin::new(
            Some(AskerService {
                asker: Some(Arc::new(NoUser)),
            }),
            Some(CompactionService {
                policy: Some(CompactionPolicy::default()),
            }),
            Some(PruneService {
                policy: PrunePolicy::default(),
            }),
            Some(AutoTitleService {
                policy: Some(TitlePolicy::default()),
            }),
        )))
        .build()
        .expect("merged policy plugin mounts alone");
    assert!(kernel
        .get::<AskerService>()
        .expect("asker service")
        .asker
        .is_some());
    assert!(kernel
        .get::<CompactionService>()
        .expect("compaction service")
        .policy
        .is_some());
    assert!(kernel.get::<PruneService>().is_some());
    assert!(kernel
        .get::<AutoTitleService>()
        .expect("auto-title service")
        .policy
        .is_some());
    drop(kernel);

    // 开关停用的能力不提供；其余仍由同一个插件提供。
    let kernel = Kernel::builder()
        .mount(Mounted::bare(PolicyPlugin::new(
            None,
            Some(CompactionService {
                policy: Some(CompactionPolicy::default()),
            }),
            Some(PruneService {
                policy: PrunePolicy::default(),
            }),
            None,
        )))
        .build()
        .expect("partial policy plugin mounts alone");
    assert!(kernel.get::<AskerService>().is_none());
    assert!(kernel.get::<AutoTitleService>().is_none());
    assert!(kernel.get::<CompactionService>().is_some());
    assert!(kernel.get::<PruneService>().is_some());
}
