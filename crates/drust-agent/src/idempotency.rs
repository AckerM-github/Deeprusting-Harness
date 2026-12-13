//! 工具调用的稳定去重键。
//!
//! 续跑的 run 可能不得不重跑一次副作用已经落地的调用：进程在 executor 返回
//! 之后、结果提交之前挂掉，日志无法区分这两种情况。这个键让遵守它的宿主把
//! 重试当作同一次调用；而结果确实已落地的调用保留记录、绝不会再跑一遍。

use sha2::{Digest, Sha256};

/// 域分隔前缀，让键在线上可辨认。
const PREFIX: &str = "idem:";

/// 一次工具调用的去重键：`idem:` 加 64 位小写十六进制。
///
/// 键是 `sha256(session_id 换行 call_id 换行 sha256_hex(arguments))`。
/// `arguments` 按模型产出的原样哈希——原始 JSON 字符串，绝不重新序列化——
/// 所以模型选择的空白与键顺序也是调用身份的一部分，同一次调用永远得到同一个
/// 键。各成分之间用换行分隔，边界错位不会让两个不同的调用撞在一起。
///
/// 保留完整 64 位摘要而不是前缀：调用方比较的是键的相等性，截短摘要只会
/// 平白换来碰撞。对同一组 `session_id`、`call_id`、`arguments` 调用两次得到
/// 相同的键，长度是 `idem:` 加 64 个十六进制字符。
pub fn idempotency_key(session_id: &str, call_id: &str, arguments: &str) -> String {
    let arguments_digest = hex::encode(Sha256::digest(arguments.as_bytes()));
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    // 固定用换行分隔各成分，避免拼接边界产生歧义。
    hasher.update(b"\n");
    hasher.update(call_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(arguments_digest.as_bytes());
    format!("{PREFIX}{}", hex::encode(hasher.finalize()))
}
