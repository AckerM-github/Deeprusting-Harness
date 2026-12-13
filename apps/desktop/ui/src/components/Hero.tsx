/** 空会话的首屏：品牌区 + 四个示例 prompt 卡片。
 * 纯展示组件，不读 store；点击卡片只是把预置 prompt 交给 App 填进输入区（不自动发送）。
 */
export interface HeroProps {
  /** 选中某张卡片时回调，参数为完整 prompt 文本。 */
  onPick(prompt: string): void;
}

/** 示例卡片的数据形状。 */
interface HeroCard {
  /** 卡片左上角的分类短标签。 */
  kicker: string;
  /** 填进输入区的示例 prompt。 */
  prompt: string;
}

/* 以下 prompt 逐字抄自旧版 index.html，改文案时两边保持一致（旧页面仍可能被打开）。 */
const CARDS: HeroCard[] = [
  {
    kicker: "仓库速读",
    prompt: "先读一遍仓库结构，再用五句话说明 crates/ 下每个 crate 的职责。",
  },
  {
    kicker: "修测试",
    prompt: "cargo test 失败了，帮我定位第一个失败用例并给出最小修复。",
  },
  {
    kicker: "加命令",
    prompt: "给桌面端加一个 Tauri 命令，返回当前会话的 token 用量。",
  },
  {
    kicker: "审 diff",
    prompt: "审查最近一次 git diff，指出并发安全上的风险。",
  },
];

/** 首屏组件；卡片列表由模块级常量驱动。 */
export function Hero({ onPick }: HeroProps) {
  return (
    <div className="hero" id="hero">
      <div className="hero-mark" aria-hidden="true">
        <svg viewBox="0 0 100 100">
          <use href="#i-mark" />
        </svg>
      </div>
      <h2 className="hero-title">DeepRusting</h2>
      <p className="hero-sub">用 Rust 写的编码 agent。读代码、跑命令、改文件，全程可中断。</p>
      <ul className="hero-cards" id="heroCards">
        {CARDS.map((card) => (
          <li key={card.kicker}>
            <button
              className="hero-card"
              type="button"
              data-prompt={card.prompt}
              onClick={() => onPick(card.prompt)}
            >
              <span className="hero-card-kicker">{card.kicker}</span>
              <span className="hero-card-text">{card.prompt}</span>
            </button>
          </li>
        ))}
      </ul>
      <p className="hero-hint">
        提示：在地址栏加 <code>?mock=chat</code> 可以直接看到一段已完成的示例对话。
      </p>
    </div>
  );
}

export default Hero;
