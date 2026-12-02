//! Windows implementation details behind [`crate::WindowsSandbox`].

pub(crate) mod acl;
pub(crate) mod env;
pub(crate) mod handle;
pub(crate) mod process;
pub(crate) mod sid;
pub(crate) mod token;
pub(crate) mod util;

pub(crate) use process::run;
