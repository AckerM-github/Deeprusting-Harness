//! 拆分后的策略服务各自是独立插件：单独挂载即可提供自己的服务，不依赖其他服务。

use std::sync::Arc;

use drust_agent::{ApprovalPolicy, CompactionPolicy, NoUser, PrunePolicy, TitlePolicy};
use drust_kernel::{Kernel, Mounted};
use drust_runtime::{
    ApprovalPlugin, ApprovalService, AskerPlugin, AskerService, AutoTitlePlugin, AutoTitleService,
    CompactionPlugin, CompactionService, PrunePlugin, PruneService, SandboxPlugin, SandboxService,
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

    let kernel = Kernel::builder()
        .mount(Mounted::bare(AskerPlugin::new(AskerService {
            asker: Some(Arc::new(NoUser)),
        })))
        .build()
        .expect("asker plugin mounts alone");
    assert!(kernel
        .get::<AskerService>()
        .expect("asker service")
        .asker
        .is_some());
    drop(kernel);

    let kernel = Kernel::builder()
        .mount(Mounted::bare(CompactionPlugin::new(CompactionService {
            policy: Some(CompactionPolicy::default()),
        })))
        .build()
        .expect("compaction plugin mounts alone");
    assert!(kernel
        .get::<CompactionService>()
        .expect("compaction service")
        .policy
        .is_some());
    drop(kernel);

    let kernel = Kernel::builder()
        .mount(Mounted::bare(PrunePlugin::new(PruneService {
            policy: PrunePolicy::default(),
        })))
        .build()
        .expect("prune plugin mounts alone");
    assert!(kernel.get::<PruneService>().is_some());
    drop(kernel);

    let kernel = Kernel::builder()
        .mount(Mounted::bare(AutoTitlePlugin::new(AutoTitleService {
            policy: Some(TitlePolicy::default()),
        })))
        .build()
        .expect("auto-title plugin mounts alone");
    assert!(kernel
        .get::<AutoTitleService>()
        .expect("auto-title service")
        .policy
        .is_some());
}
