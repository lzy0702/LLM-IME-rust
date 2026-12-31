# 标点输入：全角 / 半角 / 自动

本文描述当前实现——标点由原生 TSF 前端（`apps/ime`，LlmIme.dll）自己判定并提交，不经过任何
任何外部输入法框架。判定入口是
[input_state.cpp](../apps/ime/src/input_state.cpp) 的 `InputStateMachine::PreviewPunctuation`。

## 1. 直接上屏，不占候选列表

`，。？！；：、；：、（）《》【】「」` 等中文标点按键即上屏（引号成对交替：`'` → `‘` / `’`，
`"` → `“` / `”`），**不进入候选列表**，数字键只用来选候选。

上屏时机在 `PreviewPunctuation` 里决定，返回 `KeyAction::CommitPunctuation`：

```cpp
decision.punctuation = ...;            // 全角或半角形态
decision.commit_text  = WideFromAscii(raw_keys_);   // 未选中的拼音原样落屏
...
decision.commit_text += punctuation;   // 标点接在后面
```

如果此刻已有**新鲜候选**（`HasFreshCandidates()` 且 `consumed_keys` 覆盖整个输入），会先把当前
选中项提交、再接标点——所以「打出候选后直接按逗号」不会丢掉候选。

## 2. 三态样式

管理页「输入选项 → 标点风格」提供三态，默认**全角**（对齐微软拼音）：

| 模式 | 行为 |
|---|---|
| 全角 | 一律中文全角标点；数字之间的 `.` 仍是半角小数点（`3.14` 直接可用） |
| 半角 | 一律 ASCII 标点，适合写代码 |
| 自动 | 上文以英文/数字结尾时半角，否则全角 |

判定逻辑（`PreviewPunctuation`）：

```cpp
const bool digit = IsAsciiDigit(character);
const bool ascii = digit || punct_style_ == PunctStyle::Half ||
                   (punct_style_ == PunctStyle::Auto && last_commit_ascii_) ||
                   (character == L'.' && !composing() && last_commit_digit_);
```

四条各自对应一个真实场景：

- `digit`：数字键永远是 ASCII（`1` 不会变成 `１`）。
- `PunctStyle::Half`：显式半角模式。
- `Auto && last_commit_ascii_`：自动模式下看上屏文本的尾巴。
- `character == L'.' && !composing() && last_commit_digit_`：句号在「刚提交过数字且当前未拼写」
  时按小数点处理，这是 `3.14` 能连续输入的原因。

切换到新样式经 `POST /api/settings`（`punctStyle` 字段）立即生效，不需要重启后端或前端。

## 3. 为什么不用 librime 式的 `full_shape`

librime 的方案里 `full_shape` 一打开，会把**提交文本里的所有 ASCII 转成全角**：
`powershell` → `ｐｏｗｅｒｓｈｅｌｌ`，中英混排无法接受。librime 的
`punctuator/digit_separators` 又会在数字后把逗号按 ASCII 直接上屏，两者叠加后行为不可控。

当前实现把「转换哪些字符」的裁决权放在前端的一次按键判定里，只作用于**这一个标点键**，
不触碰已提交的正文，因此中英混排、代码片段、数字小数都能共存。

## 4. 与候选/上下文的关系

- 标点属于 `CommitPunctuation`，会推进模型上下文（`UpdateCommitHistory`），但**不学习为用户词**
  （标点与空白、单字一样被排除）。
- 引号的开合状态由 `single_quote_open_` / `double_quote_open_` 维护，逐次取反；重置 composition
  时按当前上下文继续，不会每次从头开引号。
- 半角与全角标点在上下文里按提交后的实际文本记录，模型看到的就是用户看到的。

## 5. 验证方式

标点是纯前端行为，验证不需要后端：在任意文本框中切换到 LLM 输入法，按下列顺序检查即可：

1. 直接按 `,` `.` `?` `!` → 应输出 `，` `。` `？` `！`（全角模式）。
2. 连按两次 `'` → 应得到 `‘’`；连按两次 `"` → 应得到 `“”`。
3. 输入 `3.14` → 小数点应为半角，不被替换成 `。`。
4. 输入 `powershell,` → 逗号按当前模式转换，前面的英文**不被**转全角。
5. 管理页把「标点风格」切成半角后再按键 → 立即变为 ASCII 标点。
