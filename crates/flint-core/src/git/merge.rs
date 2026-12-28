//! 三方合并冲突块解析。
//!
//! 从 Index 的三个 stage 读出 Base（`:1:`）、Ours（`:2:`）、Theirs（`:3:`），
//! 用行级三方比较把结果切成有序的 `MergeRegion`：
//!
//! - `Common`：三方一致，直接沿用。
//! - `AutoOurs`：仅 Ours 相对 Base 有改动，Theirs 未动 → 可自动采纳 Ours。
//! - `AutoTheirs`：仅 Theirs 相对 Base 有改动 → 可自动采纳 Theirs。
//! - `Conflict`：两边都相对 Base 改动且结果不同 → 必须人工选择。
//!
//! 判定逻辑基于「与 Base 比对」而不是「两两比对」：只有知道谁改了什么，
//! 才能区分「一边改、另一边没动」（可自动合并）与「两边都改」（真冲突）。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::repo::{GitRepo, TimeoutClass};

/// 区域类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeRegionKind {
    /// 三方一致。
    Common,
    /// 仅 Ours 改动，可自动采纳。
    AutoOurs,
    /// 仅 Theirs 改动，可自动采纳。
    AutoTheirs,
    /// 真实双向冲突。
    Conflict,
}

/// 合并区域的一侧（左 = Ours，右 = Theirs）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeSide {
    Ours,
    Theirs,
}

/// 行比较的空白策略。策略只影响「两行是否算相等」的判定，不改动
/// 任何一侧的原文：区域里存的始终是原始行。策略下被视为未改动的
/// 行，合并结果保留 Base 的原文（包括其空白形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WhitespacePolicy {
    /// 逐字相等（默认，与旧行为一致）。
    #[default]
    Exact,
    /// 行首与行尾的空白不敏感：仅改缩进不算改动。
    Trim,
    /// 全部空白不敏感：行内空格增减也不算改动。
    Ignore,
}

impl WhitespacePolicy {
    /// 把一行归一化成比较键。
    fn key(self, line: &str) -> String {
        match self {
            WhitespacePolicy::Exact => line.to_string(),
            WhitespacePolicy::Trim => line.trim().to_string(),
            WhitespacePolicy::Ignore => line.chars().filter(|c| !c.is_whitespace()).collect(),
        }
    }

    /// 两段行序列在策略下是否相等（长度与逐行比较键都相同）。
    fn slices_equal(self, a: &[String], b: &[String]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| self.key(x) == self.key(y))
    }
}

/// 某一侧改动的决定状态（逐侧独立处理）：
/// `»` / `«` 采纳该侧，`×` 忽略该侧；两侧都处理完
/// （采纳或忽略）该区域才算解决，只处理一侧是部分解决。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SideDecision {
    Pending,
    Accepted,
    Ignored,
}

/// 冲突解决方式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConflictResolution {
    Unresolved,
    AcceptOurs,
    AcceptTheirs,
    /// 两侧依次保留；`ours_first` 决定顺序。
    AcceptBoth {
        ours_first: bool,
    },
    /// 两侧改动都忽略，结果保留 Base 内容。
    Ignore,
    /// 只处理了一侧（另一侧仍待决定），尚不能写回。
    Partial {
        ours: SideDecision,
        theirs: SideDecision,
    },
    /// 用户手工编辑的结果。
    Custom(String),
}

impl ConflictResolution {
    pub fn is_resolved(&self) -> bool {
        !matches!(self, Self::Unresolved | Self::Partial { .. })
    }

    /// 是否只处理了一侧、另一侧仍待决定。
    pub fn is_partially_resolved(&self) -> bool {
        matches!(self, Self::Partial { .. })
    }
}

/// 一个合并区域。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRegion {
    pub kind: MergeRegionKind,
    /// Base 侧内容行。
    pub base: Vec<String>,
    /// Ours 侧内容行。
    pub ours: Vec<String>,
    /// Theirs 侧内容行。
    pub theirs: Vec<String>,
    /// 人工解决状态；`Common` 与自动区默认已解决。
    pub resolution: ConflictResolution,
}

impl MergeRegion {
    /// 某一侧当前处于什么决定状态。
    ///
    /// 自动区默认已采纳改动侧、忽略未改动侧；`Custom` 覆盖了
    /// 逐侧决定，两侧都报 `Pending`，使界面不把任一侧标为已选。
    pub fn side_decision(&self, side: MergeSide) -> SideDecision {
        use SideDecision::{Accepted, Ignored, Pending};
        let (ours, theirs) = match &self.resolution {
            ConflictResolution::Unresolved => match self.kind {
                MergeRegionKind::Common => (Accepted, Accepted),
                MergeRegionKind::AutoOurs => (Accepted, Ignored),
                MergeRegionKind::AutoTheirs => (Ignored, Accepted),
                MergeRegionKind::Conflict => (Pending, Pending),
            },
            ConflictResolution::AcceptOurs => (Accepted, Ignored),
            ConflictResolution::AcceptTheirs => (Ignored, Accepted),
            ConflictResolution::AcceptBoth { .. } => (Accepted, Accepted),
            ConflictResolution::Ignore => (Ignored, Ignored),
            ConflictResolution::Partial { ours, theirs } => (*ours, *theirs),
            ConflictResolution::Custom(_) => (Pending, Pending),
        };
        match side {
            MergeSide::Ours => ours,
            MergeSide::Theirs => theirs,
        }
    }

    /// 逐侧决定：采纳（`accept = true`）或忽略某一侧改动。
    ///
    /// 返回 `true` 表示状态确实改变。语义：
    /// 冲突区两侧分别决定，先采纳一侧只是部分解决，另一侧
    /// 随后采纳则两边都留（顺序即点击顺序），忽略则只留先
    /// 采纳的一侧；两侧都忽略保留 Base。自动区只有改动侧
    /// 可决定，忽略即撤销自动采纳、保留 Base，可再采纳恢复。
    /// `Common` 区与自动区的未改动侧拒绝决定，避免掩盖调用方错误。
    pub fn decide_side(&mut self, side: MergeSide, accept: bool) -> bool {
        match self.kind {
            MergeRegionKind::Common => return false,
            MergeRegionKind::AutoOurs if side == MergeSide::Theirs => return false,
            MergeRegionKind::AutoTheirs if side == MergeSide::Ours => return false,
            _ => {}
        }
        let target = if accept {
            SideDecision::Accepted
        } else {
            SideDecision::Ignored
        };
        if !matches!(self.resolution, ConflictResolution::Custom(_))
            && self.side_decision(side) == target
        {
            return false;
        }
        if self.kind != MergeRegionKind::Conflict {
            self.resolution = if accept {
                match side {
                    MergeSide::Ours => ConflictResolution::AcceptOurs,
                    MergeSide::Theirs => ConflictResolution::AcceptTheirs,
                }
            } else {
                ConflictResolution::Ignore
            };
            return true;
        }
        let mut ours = self.side_decision(MergeSide::Ours);
        let mut theirs = self.side_decision(MergeSide::Theirs);
        // 两边都留时的顺序：先采纳的一侧在前。
        let previously_accepted = if ours == SideDecision::Accepted {
            Some(MergeSide::Ours)
        } else if theirs == SideDecision::Accepted {
            Some(MergeSide::Theirs)
        } else {
            None
        };
        match side {
            MergeSide::Ours => ours = target,
            MergeSide::Theirs => theirs = target,
        }
        use SideDecision::{Accepted, Ignored};
        self.resolution = match (ours, theirs) {
            (Accepted, Accepted) => ConflictResolution::AcceptBoth {
                ours_first: previously_accepted != Some(MergeSide::Theirs),
            },
            (Accepted, Ignored) => ConflictResolution::AcceptOurs,
            (Ignored, Accepted) => ConflictResolution::AcceptTheirs,
            (Ignored, Ignored) => ConflictResolution::Ignore,
            _ => ConflictResolution::Partial { ours, theirs },
        };
        true
    }

    /// 该区域最终输出的行。
    ///
    /// 未解决的冲突返回 `None`，调用方据此判断能否写回。
    pub fn resolved_lines(&self) -> Option<Vec<String>> {
        match self.kind {
            MergeRegionKind::Common => Some(self.ours.clone()),
            MergeRegionKind::AutoOurs => match &self.resolution {
                // 忽略自动改动保留 Base；改选 Theirs 保留 Theirs
                // （两边改成同一内容时 Theirs 与 Ours 相同，不等于 Base）。
                ConflictResolution::Ignore => Some(self.base.clone()),
                ConflictResolution::AcceptTheirs => Some(self.theirs.clone()),
                ConflictResolution::Partial {
                    ours: SideDecision::Ignored,
                    ..
                } => Some(self.base.clone()),
                _ => Some(self.ours.clone()),
            },
            MergeRegionKind::AutoTheirs => match &self.resolution {
                ConflictResolution::Ignore => Some(self.base.clone()),
                ConflictResolution::AcceptOurs => Some(self.ours.clone()),
                ConflictResolution::Partial {
                    theirs: SideDecision::Ignored,
                    ..
                } => Some(self.base.clone()),
                _ => Some(self.theirs.clone()),
            },
            MergeRegionKind::Conflict => match &self.resolution {
                ConflictResolution::Unresolved => None,
                ConflictResolution::AcceptOurs => Some(self.ours.clone()),
                ConflictResolution::AcceptTheirs => Some(self.theirs.clone()),
                ConflictResolution::AcceptBoth { ours_first } => {
                    let mut v = Vec::with_capacity(self.ours.len() + self.theirs.len());
                    if *ours_first {
                        v.extend(self.ours.iter().cloned());
                        v.extend(self.theirs.iter().cloned());
                    } else {
                        v.extend(self.theirs.iter().cloned());
                        v.extend(self.ours.iter().cloned());
                    }
                    Some(v)
                }
                ConflictResolution::Ignore => Some(self.base.clone()),
                // 部分解决时 Result 先显示已采纳一侧；只忽略了一侧
                // 时仍是 Base。两者都还不能写回（`is_resolved` 为假，
                // `MergeFile::render` 由未解决计数把关，见下）。
                ConflictResolution::Partial { ours, theirs } => match (ours, theirs) {
                    (SideDecision::Accepted, _) => Some(self.ours.clone()),
                    (_, SideDecision::Accepted) => Some(self.theirs.clone()),
                    (SideDecision::Pending, SideDecision::Pending) => None,
                    _ => Some(self.base.clone()),
                },
                ConflictResolution::Custom(text) => {
                    Some(text.lines().map(str::to_string).collect())
                }
            },
        }
    }

    /// 某一侧相对 Base 的词级变更（见 `word_edits`）。
    ///
    /// 区间是字符偏移，相对该区域对应一侧文本以 `"\n"` 拼接后的
    /// 字符串。供界面在冲突区内做行内高亮：两侧行数不同时按整段
    /// 文本比较，不做逐行配对。
    pub fn inner_word_edits(&self, side: MergeSide) -> Vec<WordEdit> {
        let base_text = self.base.join("\n");
        let side_text = match side {
            MergeSide::Ours => self.ours.join("\n"),
            MergeSide::Theirs => self.theirs.join("\n"),
        };
        word_edits(&base_text, &side_text)
    }
}

/// 词级变更：Base 文本的字符区间 `base` 与 Other 文本的字符区间
/// `other` 互为替换关系（偏移按 Unicode 标量计，始终落在字符
/// 边界上）。纯插入时 `base` 两端相等，纯删除时 `other` 两端相等。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WordEdit {
    pub base: (usize, usize),
    pub other: (usize, usize),
}

/// 词级 diff：把两段文本切成词元（单词、空白串、单个标点；汉字等
/// 表意文字逐字成元），在词元序列上做与行级同一套的锚定 diff
/// （含公平化：变更边界优先停靠在空白词元旁），返回变更的字符
/// 区间对。文本过大（词元数乘积超上限）时退化为一处整段替换。
pub fn word_edits(base: &str, other: &str) -> Vec<WordEdit> {
    if base == other {
        return Vec::new();
    }
    let base_tokens = tokenize_words(base);
    let other_tokens = tokenize_words(other);
    let base_texts: Vec<String> = base_tokens.iter().map(|t| t.2.clone()).collect();
    let other_texts: Vec<String> = other_tokens.iter().map(|t| t.2.clone()).collect();

    let char_offset = |tokens: &[(usize, usize, String)], idx: usize| -> usize {
        if idx < tokens.len() {
            tokens[idx].0
        } else {
            tokens.last().map(|t| t.1).unwrap_or(0)
        }
    };

    anchored_edits(&base_texts, &other_texts, &base_texts, &other_texts)
        .into_iter()
        .map(|e| WordEdit {
            base: (
                char_offset(&base_tokens, e.base_start),
                char_offset(&base_tokens, e.base_end),
            ),
            other: (
                char_offset(&other_tokens, e.other_start),
                char_offset(&other_tokens, e.other_end),
            ),
        })
        .collect()
}

/// 词元：`(起始字符偏移, 结束字符偏移, 文本)`。
fn tokenize_words(text: &str) -> Vec<(usize, usize, String)> {
    #[derive(PartialEq, Clone, Copy)]
    enum Kind {
        Word,
        Space,
        Punct,
    }
    fn kind_of(c: char) -> Kind {
        if c.is_whitespace() {
            Kind::Space
        } else if c.is_alphanumeric() || c == '_' {
            Kind::Word
        } else {
            Kind::Punct
        }
    }
    /// 表意文字逐字成元，避免整句汉字被当成一个词元、高亮粒度过粗。
    fn is_ideograph(c: char) -> bool {
        matches!(c,
            '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{3040}'..='\u{30FF}'
            | '\u{AC00}'..='\u{D7AF}')
    }

    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let kind = kind_of(chars[i]);
        let mut j = i + 1;
        if kind != Kind::Punct && !is_ideograph(chars[i]) {
            while j < chars.len() && kind_of(chars[j]) == kind && !is_ideograph(chars[j]) {
                j += 1;
            }
        }
        tokens.push((i, j, chars[i..j].iter().collect()));
        i = j;
    }
    tokens
}

/// 整个文件的合并结果。
///
/// **`is_binary` 是后加的字段。** 二进制冲突时三个 stage
/// 的内容不是可切分的文本行，强行 `build_merge_regions` 只会得到一堆乱码区域；
/// UI 必须据此切换成「整文件二选一」而不是逐块选择。
/// `#[serde(default)]` 让旧版序列化数据（无该字段）仍能反序列化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeFile {
    pub path: String,
    pub regions: Vec<MergeRegion>,
    /// 该冲突是否为二进制内容。
    #[serde(default)]
    pub is_binary: bool,
    /// 原文件行尾（"\n" 或 "\r\n"），写回时保留，不得全改 LF。
    #[serde(default = "default_line_ending")]
    pub line_ending: String,
    /// 原文件末尾是否有换行，写回时保留，不得无条件补。
    #[serde(default = "default_final_newline")]
    pub final_newline: bool,
}

fn default_line_ending() -> String {
    "\n".to_string()
}

fn default_final_newline() -> bool {
    true
}

impl Default for MergeFile {
    fn default() -> Self {
        Self {
            path: String::new(),
            regions: Vec::new(),
            is_binary: false,
            line_ending: default_line_ending(),
            final_newline: true,
        }
    }
}

impl MergeFile {
    /// 未解决的冲突区域数量。
    pub fn unresolved_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| r.kind == MergeRegionKind::Conflict && !r.resolution.is_resolved())
            .count()
    }

    /// 汇总所有区域，得到最终文件内容。仍有未解决冲突时返回 `None`。
    pub fn render(&self) -> Option<String> {
        // 部分解决区域的 `resolved_lines` 有预览值，但另一侧尚未
        // 决定，绝不能据此写回。
        if self.unresolved_count() > 0 {
            return None;
        }
        let mut all: Vec<String> = Vec::new();
        for region in &self.regions {
            all.extend(region.resolved_lines()?);
        }
        if all.is_empty() {
            return Some(String::new());
        }
        let mut out = all.join(&self.line_ending);
        if self.final_newline {
            out.push_str(&self.line_ending);
        }
        Some(out)
    }

    /// 便捷操作：对全部冲突区域统一采纳某一侧。
    pub fn accept_all(&mut self, ours: bool) {
        for region in &mut self.regions {
            if region.kind == MergeRegionKind::Conflict {
                region.resolution = if ours {
                    ConflictResolution::AcceptOurs
                } else {
                    ConflictResolution::AcceptTheirs
                };
            }
        }
    }
}

/// 三方合并的核心：按行把 Base / Ours / Theirs 对齐成区域序列
/// （逐字比较口径，见 `build_merge_regions_with_policy`）。
pub fn build_merge_regions(base: &str, ours: &str, theirs: &str) -> Vec<MergeRegion> {
    build_merge_regions_with_policy(base, ours, theirs, WhitespacePolicy::Exact)
}

/// 三方合并的核心（带空白策略）：按行把 Base / Ours / Theirs 对齐
/// 成区域序列。
///
/// 实现策略：先按策略求「Ours 相对 Base」与「Theirs 相对 Base」的
/// 行级差异，再按 Base 行号把两组差异合并；两组差异覆盖同一段
/// Base 行时，比较三侧切片判定区域类型。切片比较先用精确文本，
/// 再用策略复核：两侧改到策略相等视为同改（不判冲突），一侧切片
/// 策略等于 Base 视为该侧未改。
pub fn build_merge_regions_with_policy(
    base: &str,
    ours: &str,
    theirs: &str,
    policy: WhitespacePolicy,
) -> Vec<MergeRegion> {
    let base_lines: Vec<String> = split_lines(base);
    let ours_lines: Vec<String> = split_lines(ours);
    let theirs_lines: Vec<String> = split_lines(theirs);

    let ours_edits = line_edits_with_policy(&base_lines, &ours_lines, policy);
    let theirs_edits = line_edits_with_policy(&base_lines, &theirs_lines, policy);

    let mut regions = Vec::new();
    let mut cursor = 0usize; // 当前处理到 Base 的第几行
    let mut oi = 0usize; // ours_edits 指针
    let mut ti = 0usize; // theirs_edits 指针

    while oi < ours_edits.len() || ti < theirs_edits.len() {
        let next_ours = ours_edits.get(oi);
        let next_theirs = theirs_edits.get(ti);

        let (start, use_ours, use_theirs) = match (next_ours, next_theirs) {
            (Some(o), Some(t)) => {
                let start = o.base_start.min(t.base_start);
                if edits_overlap(o, t) {
                    (start, true, true)
                } else if o.base_start < t.base_start {
                    (o.base_start, true, false)
                } else {
                    (t.base_start, false, true)
                }
            }
            (Some(o), None) => (o.base_start, true, false),
            (None, Some(t)) => (t.base_start, false, true),
            (None, None) => break,
        };

        // 输出 start 之前的公共段。
        if start > cursor {
            let common: Vec<String> = base_lines[cursor..start].to_vec();
            regions.push(MergeRegion {
                kind: MergeRegionKind::Common,
                base: common.clone(),
                ours: common.clone(),
                theirs: common,
                resolution: ConflictResolution::Unresolved,
            });
        }

        if use_ours && use_theirs {
            // 贪心合并所有与当前冲突区段重叠的双方编辑，避免桥接编辑被切散。
            let mut o_end = oi + 1;
            let mut t_end = ti + 1;
            let c_start = ours_edits[oi].base_start.min(theirs_edits[ti].base_start);
            let mut c_end = ours_edits[oi].base_end.max(theirs_edits[ti].base_end);

            loop {
                let mut extended = false;
                while o_end < ours_edits.len() && overlaps_span(&ours_edits[o_end], c_start, c_end)
                {
                    c_end = c_end.max(ours_edits[o_end].base_end);
                    o_end += 1;
                    extended = true;
                }
                while t_end < theirs_edits.len()
                    && overlaps_span(&theirs_edits[t_end], c_start, c_end)
                {
                    c_end = c_end.max(theirs_edits[t_end].base_end);
                    t_end += 1;
                    extended = true;
                }
                if !extended {
                    break;
                }
            }

            let base_slice: Vec<String> = base_lines[c_start..c_end].to_vec();
            let ours_slice =
                apply_edits_in_span(&base_lines, c_start, c_end, &ours_edits[oi..o_end]);
            let theirs_slice =
                apply_edits_in_span(&base_lines, c_start, c_end, &theirs_edits[ti..t_end]);

            let kind = if ours_slice == theirs_slice
                || policy.slices_equal(&ours_slice, &theirs_slice)
            {
                // 两边改成了同样的内容（策略下相等也算），不算冲突。
                MergeRegionKind::AutoOurs
            } else if ours_slice == base_slice || policy.slices_equal(&ours_slice, &base_slice) {
                MergeRegionKind::AutoTheirs
            } else if theirs_slice == base_slice || policy.slices_equal(&theirs_slice, &base_slice)
            {
                MergeRegionKind::AutoOurs
            } else {
                MergeRegionKind::Conflict
            };

            regions.push(MergeRegion {
                kind,
                base: base_slice,
                ours: ours_slice,
                theirs: theirs_slice,
                resolution: ConflictResolution::Unresolved,
            });
            cursor = c_end;
            oi = o_end;
            ti = t_end;
        } else if use_ours {
            let o = &ours_edits[oi];
            let base_slice = base_lines[o.base_start..o.base_end].to_vec();
            regions.push(MergeRegion {
                kind: MergeRegionKind::AutoOurs,
                base: base_slice,
                ours: o.replacement.clone(),
                theirs: base_lines[o.base_start..o.base_end].to_vec(),
                resolution: ConflictResolution::Unresolved,
            });
            cursor = o.base_end;
            oi += 1;
        } else {
            let t = &theirs_edits[ti];
            let base_slice = base_lines[t.base_start..t.base_end].to_vec();
            regions.push(MergeRegion {
                kind: MergeRegionKind::AutoTheirs,
                base: base_slice.clone(),
                ours: base_slice,
                theirs: t.replacement.clone(),
                resolution: ConflictResolution::Unresolved,
            });
            cursor = t.base_end;
            ti += 1;
        }
    }

    // 尾部剩余公共段。
    if cursor < base_lines.len() {
        let tail: Vec<String> = base_lines[cursor..].to_vec();
        regions.push(MergeRegion {
            kind: MergeRegionKind::Common,
            base: tail.clone(),
            ours: tail.clone(),
            theirs: tail,
            resolution: ConflictResolution::Unresolved,
        });
    }

    regions
}

/// 一处行级改动：把 Base 的 `[base_start, base_end)` 换成 `replacement`。
#[derive(Debug, Clone, PartialEq, Eq)]
struct LineEdit {
    base_start: usize,
    base_end: usize,
    replacement: Vec<String>,
}

fn split_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    text.lines().map(str::to_string).collect()
}

/// 两个 `LineEdit` 是否在 Base 上存在重叠或同点插入冲突。
fn edits_overlap(a: &LineEdit, b: &LineEdit) -> bool {
    (a.base_start < b.base_end && b.base_start < a.base_end) || a.base_start == b.base_start
}

/// 某条编辑是否落在当前已聚合的 `[span_start, span_end)` 冲突区间内。
fn overlaps_span(edit: &LineEdit, span_start: usize, span_end: usize) -> bool {
    (edit.base_start < span_end && span_start < edit.base_end)
        || (edit.base_start == edit.base_end
            && edit.base_start >= span_start
            && edit.base_start < span_end)
        || (span_start == span_end && edit.base_start == span_start)
}

/// 将一段 Base 区间内的多条编辑顺序应用，得到该侧的完整内容行。
fn apply_edits_in_span(
    base: &[String],
    span_start: usize,
    span_end: usize,
    edits: &[LineEdit],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = span_start;
    for edit in edits {
        if edit.base_start > pos {
            out.extend(base[pos..edit.base_start].iter().cloned());
        }
        out.extend(edit.replacement.iter().cloned());
        pos = edit.base_end;
    }
    if pos < span_end {
        out.extend(base[pos..span_end].iter().cloned());
    }
    out
}

/// 带两侧坐标的一处改动：把 Base 的 `[base_start, base_end)` 换成
/// Other 的 `[other_start, other_end)`。公平化滑动需要同时知道两侧
/// 坐标，`LineEdit` 的 `replacement` 视图由它导出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnchoredEdit {
    base_start: usize,
    base_end: usize,
    other_start: usize,
    other_end: usize,
}

/// 一行是否「不重要」：去掉空白后为空。变更边界优先停靠在这类行
/// 旁边，让插入/删除落在段落空隙而不是重复内容的中间。
fn is_unimportant_line(line: &str) -> bool {
    line.trim().is_empty()
}

/// 求 `other` 相对 `base` 的多段行级改动（LCS 切分 + 公平化）。
///
/// 先剥离首尾完全相同的公共前后缀，再对中间区间做行级 LCS，
/// 把连续未匹配的间隙合并为独立的 `LineEdit`。这样双方改在不同区域时
/// 能分别自动采纳，不会把整文件坍缩成单个冲突块。
///
/// LCS 的原始落点带有任意性：同一处插入在重复行之间可以停在多个
/// 等价位置。因此最后统一过一道公平化（见 `fair_edits`），把变更
/// 边界滑动到空行旁边，避免变更块落在不自然的位置。
/// 逐字口径的行级改动（生产路径走 `line_edits_with_policy`，
/// 此包装只供单测直接断言 diff 落点）。
#[cfg(test)]
fn line_edits(base: &[String], other: &[String]) -> Vec<LineEdit> {
    line_edits_with_policy(base, other, WhitespacePolicy::Exact)
}

/// 按空白策略求行级改动：比较键是策略归一化后的行，坐标与
/// `replacement` 内容始终指向原始行。
fn line_edits_with_policy(
    base: &[String],
    other: &[String],
    policy: WhitespacePolicy,
) -> Vec<LineEdit> {
    let base_keys: Vec<String> = base.iter().map(|l| policy.key(l)).collect();
    let other_keys: Vec<String> = other.iter().map(|l| policy.key(l)).collect();
    anchored_edits(base, other, &base_keys, &other_keys)
        .into_iter()
        .map(|e| LineEdit {
            base_start: e.base_start,
            base_end: e.base_end,
            replacement: other[e.other_start..e.other_end].to_vec(),
        })
        .collect()
}

/// 行级 diff 的主体：`base_keys` / `other_keys` 是参与相等比较的键
/// （精确比较时就是行本身；空白策略下是归一化后的行，见
/// `build_merge_regions_with_policy`），产出的坐标始终指向原始行。
fn anchored_edits<K: PartialEq>(
    base: &[String],
    other: &[String],
    base_keys: &[K],
    other_keys: &[K],
) -> Vec<AnchoredEdit> {
    debug_assert_eq!(base.len(), base_keys.len());
    debug_assert_eq!(other.len(), other_keys.len());

    // 公共前缀。
    let mut prefix = 0;
    while prefix < base.len() && prefix < other.len() && base_keys[prefix] == other_keys[prefix] {
        prefix += 1;
    }
    // 公共后缀（不与前缀重叠）。
    let mut suffix = 0;
    while suffix < base.len() - prefix
        && suffix < other.len() - prefix
        && base_keys[base.len() - 1 - suffix] == other_keys[other.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let base_end = base.len() - suffix;
    let other_end = other.len() - suffix;

    if prefix == base_end && prefix == other_end {
        return Vec::new();
    }

    let m = base_end - prefix;
    let n = other_end - prefix;

    // 极端大改动退化为单段替换，防止 DP 表占用过多内存。
    const MAX_DP_CELLS: usize = 1_000_000;
    if m == 0 || n == 0 || m.saturating_mul(n) > MAX_DP_CELLS {
        let mut edits = vec![AnchoredEdit {
            base_start: prefix,
            base_end,
            other_start: prefix,
            other_end,
        }];
        fair_edits(base, other, base_keys, other_keys, &mut edits);
        return edits;
    }

    let b_keys = &base_keys[prefix..base_end];
    let o_keys = &other_keys[prefix..other_end];

    // 自底向上求 LCS 长度表。
    let cols = n + 1;
    let mut dp = vec![0u32; (m + 1) * cols];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * cols + j] = if b_keys[i] == o_keys[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }

    // 回溯出所有公共锚点，把锚点之间的差异切分成独立的改动。
    let mut edits = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    let mut edit_b_start = 0usize;
    let mut edit_o_start = 0usize;

    while i < m && j < n {
        if b_keys[i] == o_keys[j] {
            if i > edit_b_start || j > edit_o_start {
                edits.push(AnchoredEdit {
                    base_start: prefix + edit_b_start,
                    base_end: prefix + i,
                    other_start: prefix + edit_o_start,
                    other_end: prefix + j,
                });
            }
            i += 1;
            j += 1;
            edit_b_start = i;
            edit_o_start = j;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }

    if edit_b_start < m || edit_o_start < n {
        edits.push(AnchoredEdit {
            base_start: prefix + edit_b_start,
            base_end,
            other_start: prefix + edit_o_start,
            other_end,
        });
    }

    fair_edits(base, other, base_keys, other_keys, &mut edits);
    edits
}

/// 公平化：滑动每处改动的边界，使变更块停靠在自然的位置。
///
/// 一处改动可以在一个区间内整体平移而不改变 diff 的含义（平移的
/// 条件是被移出改动末尾的行与移入改动开头的行相等，即「旋转等价」）。
/// 原始 LCS 在这个区间内选哪个位置纯属回溯方向的任意结果，重复行
/// 之间尤其明显。平移的目标按优先级：
///
/// 1. 改动起点紧挨空行（前一行或后一行是空行）——插入/删除落在
///    段落边界，而不是重复内容的中间；
/// 2. 改动自身以空行开头或结尾——空行归属改动块而不是公共段。
///
/// 两级都不命中时保持原位。平移不得越过相邻改动；平移后相接的
/// 改动合并为一处，避免出现零间隔的碎块。
fn fair_edits<K: PartialEq>(
    base: &[String],
    other: &[String],
    base_keys: &[K],
    other_keys: &[K],
    edits: &mut Vec<AnchoredEdit>,
) {
    for idx in 0..edits.len() {
        let e = edits[idx];
        let (min_base, min_other) = if idx == 0 {
            (0, 0)
        } else {
            (edits[idx - 1].base_end, edits[idx - 1].other_end)
        };
        let (max_base, max_other) = if idx + 1 < edits.len() {
            (edits[idx + 1].base_start, edits[idx + 1].other_start)
        } else {
            (base.len(), other.len())
        };

        // 可平移量：向后（向文件头）与向前（向文件尾）各能走几步。
        // 平移一步的等价条件：向后移时，改动末尾前一行在两侧相等
        // （该行由「已匹配」转为改动的一部分，同时改动开头一行转回
        // 已匹配）；向前移时，改动开头一行在两侧相等。
        let mut back = 0usize;
        while e.base_start - back > min_base
            && e.other_start - back > min_other
            && base_keys[e.base_end - back - 1] == other_keys[e.other_end - back - 1]
        {
            back += 1;
        }
        let mut fwd = 0usize;
        while e.base_start + fwd < max_base
            && e.other_start + fwd < max_other
            && base_keys[e.base_start + fwd] == other_keys[e.other_start + fwd]
        {
            fwd += 1;
        }
        if back == 0 && fwd == 0 {
            continue;
        }

        let shift = pick_fair_shift(base, other, &e, back, fwd);
        if shift != 0 {
            let e = &mut edits[idx];
            e.base_start = (e.base_start as isize + shift) as usize;
            e.base_end = (e.base_end as isize + shift) as usize;
            e.other_start = (e.other_start as isize + shift) as usize;
            e.other_end = (e.other_end as isize + shift) as usize;
        }
    }

    // 平移后相接的改动合并。
    let mut merged: Vec<AnchoredEdit> = Vec::with_capacity(edits.len());
    for e in edits.drain(..) {
        if let Some(last) = merged.last_mut() {
            let last: &mut AnchoredEdit = last;
            if last.base_end == e.base_start && last.other_end == e.other_start {
                last.base_end = e.base_end;
                last.other_end = e.other_end;
                continue;
            }
        }
        merged.push(e);
    }
    *edits = merged;
}

/// 在可平移区间内为一处改动选位置，返回相对当前起点的位移
/// （正数向文件尾，负数向文件头）。先看未变更侧（Base 行）的
/// 空行停靠，再看改动自身（Other 行）的空行停靠；同级内先向前。
fn pick_fair_shift(
    base: &[String],
    other: &[String],
    e: &AnchoredEdit,
    back: usize,
    fwd: usize,
) -> isize {
    // 位置 p 是否让改动起点紧挨 Base 侧的空行。
    let docks_base = |p: usize| {
        (p >= 1 && is_unimportant_line(&base[p - 1]))
            || (p < base.len() && is_unimportant_line(&base[p]))
    };
    // 位置 p 是否让改动自身以 Other 侧的空行开头或结尾。
    let docks_other = |shift: isize| {
        let os = (e.other_start as isize + shift) as usize;
        let oe = (e.other_end as isize + shift) as usize;
        oe > os && (is_unimportant_line(&other[os]) || is_unimportant_line(&other[oe - 1]))
    };

    let candidates = |pred: &dyn Fn(isize) -> bool| -> Option<isize> {
        if pred(0) {
            return Some(0);
        }
        for f in 1..=fwd {
            if pred(f as isize) {
                return Some(f as isize);
            }
        }
        for b in 1..=back {
            if pred(-(b as isize)) {
                return Some(-(b as isize));
            }
        }
        None
    };

    if let Some(s) = candidates(&|s| docks_base((e.base_start as isize + s) as usize)) {
        return s;
    }
    if let Some(s) = candidates(&|s| docks_other(s)) {
        return s;
    }
    0
}

/// 判定 `git show :<stage>:<path>` 的 stderr 是否属于「该 stage 本来就不存在」。
///
/// 这些报错来自真实 git，必须按 stage 号精确匹配 —— 因为同一个文件在不同
/// stage 上的缺失是不同含义（缺 `:1:` 是 add/add，缺 `:2:`/`:3:` 是删改冲突），
/// 而「报错里出现了别的 stage 号」恰恰说明当前 stage 应该存在，属于真实故障。
///
/// 收录的模式（实测自 git 2.x）：
/// - `fatal: path 'x' is in the index, but not at stage 2`
/// - `fatal: path 'x' exists on disk, but not in 'MERGE_HEAD'`
/// - `fatal: path 'x' does not exist in 'MERGE_HEAD'`
/// - `fatal: Path 'x' does not exist in 'HEAD'`
/// - `fatal: path 'x' does not exist (neither on disk nor in the index)`
///
/// 最后一条要小心：路径完全不存在时也报这句，此时三个 stage 会全部缺失，
/// 结果是「三方皆空 → 全部 Common」，对 UI 表现为空文件，不会误报错误。
fn is_missing_stage_error(stderr: &str, stage: u8) -> bool {
    if stderr.is_empty() {
        return false;
    }
    // 报错里明确点名了当前 stage 号 —— 这是最强的信号。
    let stage_marker = format!("not at stage {stage}");
    if stderr.contains(&stage_marker) {
        return true;
    }
    // 报错里点名的是**别的** stage 号：说明 git 认为当前 stage 该有内容，
    // 当前的失败另有原因，必须当真实错误抛出去。
    let other_stage = stderr.contains("not at stage ") && !stderr.contains(&stage_marker);
    if other_stage {
        return false;
    }

    const MISSING_PATTERNS: &[&str] = &[
        // `fatal: path 'x' does not exist in 'MERGE_HEAD'`
        // `fatal: Path 'x' does not exist in 'HEAD'`
        "does not exist in",
        // `fatal: path 'x' exists on disk, but not in 'MERGE_HEAD'`
        "exists on disk, but not in",
        // `fatal: path 'x' does not exist (neither on disk nor in the index)`
        "neither on disk nor in the index",
        // `error: path 'x' is not in index`（部分子命令的措辞）
        "not in index",
        // `fatal: path 'x' is in the index, but not at stage N`
        "is in the index, but not at stage",
    ];
    MISSING_PATTERNS.iter().any(|p| stderr.contains(p))
}

impl GitRepo {
    /// 读取冲突文件的三个版本并解析为区域。
    ///
    /// # 缺失 stage 的处理
    ///
    /// 三类冲突必然缺失某个 stage，这是正常状态而非错误：
    /// - Modify/Delete：一边改、一边删 → 缺失 `:2:`（ours 被删）或 `:3:`。
    /// - Delete/Modify：反向，同样缺一侧。
    /// - Add/Add：两边各自新增同名文件，没有共同祖先 → 缺失 `:1:`（base）。
    ///
    /// 缺失的 stage 一律当作**空内容**参与三方比对：空 base 会让「两边都新增」
    /// 自然判为冲突，空 ours/theirs 会让「一边删空」自然判为冲突，
    /// 语义正好正确，无需为每种组合写特判。
    ///
    /// # 二进制冲突
    ///
    /// 二进制文件没有可切分的文本行，三方比对没有意义。这里先看内容里是否含
    /// `NUL` 字节，若是则直接返回一个带 `is_binary = true`、`regions` 为空的
    /// [`MergeFile`]，由 UI 切换成整文件「保留我方 / 采用对方」二选一。
    /// 这样比在二进制字节上跑行级 LCS 更诚实，也不会让 `render()` 产出损坏的数据。
    pub fn merge_file(&self, path: &str) -> Result<MergeFile> {
        let base = self.read_stage(path, 1)?;
        let ours = self.read_stage(path, 2)?;
        let theirs = self.read_stage(path, 3)?;

        // 任一存在的 stage 含 NUL 即视为二进制。缺失的 stage 是空的，不参与判断。
        let is_binary = [&base, &ours, &theirs]
            .into_iter()
            .flatten()
            .any(|bytes| bytes.contains(&0u8));

        if is_binary {
            return Ok(MergeFile {
                path: path.to_string(),
                regions: Vec::new(),
                is_binary: true,
                ..MergeFile::default()
            });
        }

        // 到这里可以安全地按文本处理：`from_utf8_lossy` 只会影响极端编码，
        // 且行级合并对少量替换字符是鲁棒的。
        let decode = |b: Option<Vec<u8>>| {
            b.map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                .unwrap_or_default()
        };
        let base_text = decode(base);
        let ours_text = decode(ours);
        let theirs_text = decode(theirs);
        // 行尾与末尾换行以 ours 为准（缺失时 theirs、再 base）：
        // 写回不得把 CRLF 全改 LF，也不得给无末尾换行文件补换行。
        let reference = [&ours_text, &theirs_text, &base_text]
            .into_iter()
            .find(|t| !t.is_empty());
        let (line_ending, final_newline) = match reference {
            Some(t) => (
                if t.contains("\r\n") { "\r\n" } else { "\n" }.to_string(),
                t.ends_with('\n'),
            ),
            None => (default_line_ending(), true),
        };
        Ok(MergeFile {
            path: path.to_string(),
            regions: build_merge_regions(&base_text, &ours_text, &theirs_text),
            is_binary: false,
            line_ending,
            final_newline,
        })
    }

    /// 读取 Index 中指定 stage 的文件内容（保留原始尾随空白，不做 trim）。
    ///
    /// 返回 `Ok(None)` 表示**该 stage 在 Index 中不存在**，`Ok(Some(bytes))`
    /// 表示读到了内容。区分二者是本模块最关键的语义：
    ///
    /// 旧实现把所有非零退出都当「空内容」，于是 `git show` 的真实报错
    /// （仓库损坏、路径非法、权限问题）也被静默吞掉，用户只会看到一份
    /// 内容莫名缺失的冲突视图，无从排查。这里改为显式判定：
    /// - stderr 命中「stage 不存在」的已知模式 → `Ok(None)`
    /// - 其它任何失败 → `Err(GitError::CommandFailed)`，保留原始 stderr
    fn read_stage(&self, path: &str, stage: u8) -> Result<Option<Vec<u8>>> {
        let spec = format!(":{stage}:{path}");
        let mut cmd = self.git_command();
        cmd.args(["show", &spec]);
        let output = self.run_command(cmd, TimeoutClass::Read, &["show", &spec])?;

        if output.status.success() {
            return Ok(Some(output.stdout));
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if is_missing_stage_error(&stderr, stage) {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            code: output.status.code(),
            stderr,
        })
    }

    /// 写回解决后的内容并标记为已解决。
    pub fn resolve_merge(&self, path: &str, content: &str) -> Result<()> {
        let rel = std::path::Path::new(path);
        if path.trim().is_empty()
            || rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: format!("非法的合并路径 `{path}`：必须在仓库根目录下"),
            });
        }
        self.run_exclusive(|| {
            let full = self.root().join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file_name = full.file_name().and_then(|n| n.to_str()).unwrap_or("merge");
            let tmp = full.with_file_name(format!("{file_name}.merge_tmp"));
            {
                use std::io::Write;
                let mut f = std::fs::File::create(&tmp)?;
                f.write_all(content.as_bytes())?;
                f.sync_all()?;
            }
            if let Err(e) = std::fs::rename(&tmp, &full) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }

            let spec = crate::git::repo::literal_pathspec(path);
            let out = self.run_logged(&["add", "--", &spec])?;
            if !out.success {
                return Err(crate::error::GitError::CommandFailed {
                    code: out.exit_code,
                    stderr: out.stderr,
                });
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 每个测试独立临时仓库，避免并行执行时互相踩踏。
    ///
    /// 与 `repo.rs` / `actions.rs` 里的同名结构保持一致的做法：
    /// 目录名带上进程号与自增序号，drop 时清理。
    struct ConflictRepo {
        dir: PathBuf,
    }

    impl ConflictRepo {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("flint_merge_{tag}_{}_{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp repo");
            let repo = Self { dir };
            repo.ok(&["init", "-b", "main"]);
            repo.ok(&["config", "user.email", "test@flint.invalid"]);
            repo.ok(&["config", "user.name", "FlintEdit Test"]);
            repo.ok(&["config", "commit.gpgsign", "false"]);
            repo.ok(&["config", "core.autocrlf", "false"]);
            repo
        }

        /// 跑 git 并要求成功。
        fn ok(&self, args: &[&str]) {
            let out = self.raw(args);
            assert!(
                out.status.success(),
                "git {:?} 失败: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }

        /// 跑 git 并返回原始输出（用于预期失败的 merge）。
        fn raw(&self, args: &[&str]) -> std::process::Output {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args(args)
                .output()
                .expect("spawn git")
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.dir.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).expect("create parent");
            }
            std::fs::write(p, content).expect("write file");
        }

        fn write_bytes(&self, rel: &str, content: &[u8]) {
            let p = self.dir.join(rel);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).expect("create parent");
            }
            std::fs::write(p, content).expect("write file");
        }

        fn remove(&self, rel: &str) {
            std::fs::remove_file(self.dir.join(rel)).expect("remove file");
        }

        fn commit_all(&self, message: &str) {
            self.ok(&["add", "-A"]);
            self.ok(&["commit", "-m", message]);
        }

        fn open(&self) -> GitRepo {
            GitRepo::open(&self.dir).expect("open repo")
        }

        /// 直接读 Index 的某个 stage，用来断言「确实缺失」。
        fn stage_exists(&self, stage: u8, rel: &str) -> bool {
            self.raw(&["show", &format!(":{stage}:{rel}")])
                .status
                .success()
        }
    }

    impl Drop for ConflictRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn lines(v: &[&str]) -> String {
        v.join("\n")
    }

    #[test]
    fn identical_input_is_all_common() {
        let text = lines(&["a", "b", "c"]);
        let regions = build_merge_regions(&text, &text, &text);
        assert!(regions.iter().all(|r| r.kind == MergeRegionKind::Common));
        assert_eq!(regions[0].ours, vec!["a", "b", "c"]);
    }

    #[test]
    fn only_ours_changed_is_auto_ours() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "X", "c"]);
        let theirs = base.clone();

        let regions = build_merge_regions(&base, &ours, &theirs);
        let kinds: Vec<_> = regions.iter().map(|r| r.kind).collect();
        assert!(
            kinds.contains(&MergeRegionKind::AutoOurs),
            "kinds: {kinds:?}"
        );

        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.render().unwrap(), "a\nX\nc\n");
        assert_eq!(merged.unresolved_count(), 0);
    }

    #[test]
    fn only_theirs_changed_is_auto_theirs() {
        let base = lines(&["a", "b", "c"]);
        let ours = base.clone();
        let theirs = lines(&["a", "Y", "c"]);

        let regions = build_merge_regions(&base, &ours, &theirs);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.render().unwrap(), "a\nY\nc\n");
    }

    #[test]
    fn both_changed_differently_is_conflict() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let regions = build_merge_regions(&base, &ours, &theirs);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 1);
        assert!(merged.render().is_none(), "未解决时不应能写回");
    }

    #[test]
    fn accepting_ours_resolves_conflict() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        merged.accept_all(true);
        assert_eq!(merged.unresolved_count(), 0);
        assert_eq!(merged.render().unwrap(), "a\nOURS\nc\n");
    }

    #[test]
    fn accepting_theirs_resolves_conflict() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        merged.accept_all(false);
        assert_eq!(merged.render().unwrap(), "a\nTHEIRS\nc\n");
    }

    #[test]
    fn accept_both_ours_first() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        for region in &mut merged.regions {
            if region.kind == MergeRegionKind::Conflict {
                region.resolution = ConflictResolution::AcceptBoth { ours_first: true };
            }
        }
        assert_eq!(merged.render().unwrap(), "a\nOURS\nTHEIRS\nc\n");
    }

    #[test]
    fn accept_both_theirs_first() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        for region in &mut merged.regions {
            if region.kind == MergeRegionKind::Conflict {
                region.resolution = ConflictResolution::AcceptBoth { ours_first: false };
            }
        }
        assert_eq!(merged.render().unwrap(), "a\nTHEIRS\nOURS\nc\n");
    }

    #[test]
    fn same_change_on_both_sides_is_not_conflict() {
        let base = lines(&["a", "b", "c"]);
        let both = lines(&["a", "SAME", "c"]);

        let regions = build_merge_regions(&base, &both, &both);
        assert!(
            regions.iter().all(|r| r.kind != MergeRegionKind::Conflict),
            "相同改动不应判为冲突"
        );
    }

    #[test]
    fn custom_resolution_is_used() {
        let base = lines(&["a", "b", "c"]);
        let ours = lines(&["a", "OURS", "c"]);
        let theirs = lines(&["a", "THEIRS", "c"]);

        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        for region in &mut merged.regions {
            if region.kind == MergeRegionKind::Conflict {
                region.resolution = ConflictResolution::Custom("手工编辑".to_string());
            }
        }
        assert_eq!(merged.render().unwrap(), "a\n手工编辑\nc\n");
    }

    #[test]
    fn pure_addition_on_one_side() {
        let base = lines(&["a", "c"]);
        let ours = lines(&["a", "b", "c"]);
        let theirs = base.clone();

        let regions = build_merge_regions(&base, &ours, &theirs);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.render().unwrap(), "a\nb\nc\n");
    }

    #[test]
    fn resolution_state_flags() {
        assert!(!ConflictResolution::Unresolved.is_resolved());
        assert!(ConflictResolution::AcceptOurs.is_resolved());
        assert!(ConflictResolution::AcceptTheirs.is_resolved());
        assert!(ConflictResolution::AcceptBoth { ours_first: true }.is_resolved());
        assert!(ConflictResolution::Ignore.is_resolved());
        assert!(ConflictResolution::Custom("x".into()).is_resolved());
        let partial = ConflictResolution::Partial {
            ours: SideDecision::Accepted,
            theirs: SideDecision::Pending,
        };
        assert!(!partial.is_resolved());
        assert!(partial.is_partially_resolved());
    }

    fn conflict_file() -> MergeFile {
        MergeFile {
            path: "f".into(),
            regions: build_merge_regions(
                &lines(&["a", "b", "c"]),
                &lines(&["a", "OURS", "c"]),
                &lines(&["a", "THEIRS", "c"]),
            ),
            is_binary: false,
            ..MergeFile::default()
        }
    }

    fn conflict_region_mut(file: &mut MergeFile) -> &mut MergeRegion {
        file.regions
            .iter_mut()
            .find(|r| r.kind == MergeRegionKind::Conflict)
            .expect("应有冲突区")
    }

    /// 只采纳一侧是部分解决：Result 有预览，但不能写回；
    /// 随后忽略另一侧才真正解决。
    #[test]
    fn accepting_one_side_is_partial_until_other_side_decided() {
        let mut merged = conflict_file();
        assert!(conflict_region_mut(&mut merged).decide_side(MergeSide::Ours, true));
        assert_eq!(merged.unresolved_count(), 1);
        assert!(merged.render().is_none(), "部分解决不得写回");
        let region = conflict_region_mut(&mut merged);
        assert_eq!(region.resolved_lines(), Some(vec!["OURS".to_string()]));
        assert_eq!(
            region.side_decision(MergeSide::Ours),
            SideDecision::Accepted
        );
        assert_eq!(
            region.side_decision(MergeSide::Theirs),
            SideDecision::Pending
        );
        // 重复采纳同一侧无变化。
        assert!(!region.decide_side(MergeSide::Ours, true));
        assert!(region.decide_side(MergeSide::Theirs, false));
        assert_eq!(region.resolution, ConflictResolution::AcceptOurs);
        assert_eq!(merged.unresolved_count(), 0);
        assert_eq!(merged.render().unwrap(), "a\nOURS\nc\n");
    }

    /// 两侧都忽略保留 Base；只忽略一侧时 Result 先显示 Base。
    #[test]
    fn ignoring_both_sides_keeps_base() {
        let mut merged = conflict_file();
        let region = conflict_region_mut(&mut merged);
        assert!(region.decide_side(MergeSide::Theirs, false));
        assert_eq!(region.resolved_lines(), Some(vec!["b".to_string()]));
        assert!(merged.render().is_none());
        let region = conflict_region_mut(&mut merged);
        assert!(region.decide_side(MergeSide::Ours, false));
        assert_eq!(region.resolution, ConflictResolution::Ignore);
        assert_eq!(merged.unresolved_count(), 0);
        assert_eq!(merged.render().unwrap(), "a\nb\nc\n");
    }

    /// 先采纳 Theirs 再采纳 Ours：两边都留且 Theirs 在前。
    #[test]
    fn accepting_both_sides_keeps_click_order() {
        let mut merged = conflict_file();
        let region = conflict_region_mut(&mut merged);
        assert!(region.decide_side(MergeSide::Theirs, true));
        assert!(region.decide_side(MergeSide::Ours, true));
        assert_eq!(
            region.resolution,
            ConflictResolution::AcceptBoth { ours_first: false }
        );
        assert_eq!(merged.render().unwrap(), "a\nTHEIRS\nOURS\nc\n");
        // 已解决后忽略一侧，退回只留另一侧。
        let region = conflict_region_mut(&mut merged);
        assert!(region.decide_side(MergeSide::Theirs, false));
        assert_eq!(region.resolution, ConflictResolution::AcceptOurs);
        assert_eq!(merged.render().unwrap(), "a\nOURS\nc\n");
    }

    /// 自动区忽略改动侧保留 Base，可再采纳恢复；未改动侧不可决定。
    #[test]
    fn ignoring_auto_change_keeps_base_and_can_reaccept() {
        let mut merged = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(
                &lines(&["a", "b", "c"]),
                &lines(&["a", "X", "c"]),
                &lines(&["a", "b", "c"]),
            ),
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.render().unwrap(), "a\nX\nc\n");
        let region = merged
            .regions
            .iter_mut()
            .find(|r| r.kind == MergeRegionKind::AutoOurs)
            .expect("应有自动区");
        assert!(
            !region.decide_side(MergeSide::Theirs, true),
            "未改动侧不可决定"
        );
        assert!(region.decide_side(MergeSide::Ours, false));
        assert_eq!(merged.render().unwrap(), "a\nb\nc\n");
        let region = merged
            .regions
            .iter_mut()
            .find(|r| r.kind == MergeRegionKind::AutoOurs)
            .expect("应有自动区");
        assert!(region.decide_side(MergeSide::Ours, true));
        assert_eq!(merged.render().unwrap(), "a\nX\nc\n");
    }

    #[test]
    fn line_edits_detects_middle_change() {
        let base: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        let other: Vec<String> = ["a", "X", "c"].iter().map(|s| s.to_string()).collect();
        let edits = line_edits(&base, &other);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].base_start, 1);
        assert_eq!(edits[0].base_end, 2);
        assert_eq!(edits[0].replacement, vec!["X"]);
    }

    #[test]
    fn line_edits_empty_when_identical() {
        let base: Vec<String> = ["a", "b"].iter().map(|s| s.to_string()).collect();
        assert!(line_edits(&base, &base).is_empty());
    }

    /// 公平化：重复行之间插入时，落点应停靠在空行之后，
    /// 而不是由 LCS 回溯任意决定的等价位置。
    #[test]
    fn fair_diff_docks_insertion_after_blank_line() {
        let base: Vec<String> = ["A", "", "A", "B"].iter().map(|s| s.to_string()).collect();
        let other: Vec<String> = ["A", "", "A", "A", "B"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let edits = line_edits(&base, &other);
        assert_eq!(edits.len(), 1);
        // 插入点在空行（index 1）之后的 index 2，而不是第二个 A 之后。
        assert_eq!(edits[0].base_start, 2);
        assert_eq!(edits[0].base_end, 2);
        assert_eq!(edits[0].replacement, vec!["A"]);
    }

    /// 公平化不得改变 diff 的含义：删除点不能为了停靠空行而滑到
    /// 内容不同的行上（删除的必须是第二个重复块，而不是空行加首行）。
    #[test]
    fn fair_diff_never_slides_deletion_across_different_content() {
        let base: Vec<String> = ["A", "B", "", "A", "B"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let other: Vec<String> = ["A", "B", ""].iter().map(|s| s.to_string()).collect();
        let edits = line_edits(&base, &other);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].base_start, 3);
        assert_eq!(edits[0].base_end, 5);
        assert!(edits[0].replacement.is_empty());
    }

    /// Trim 策略：仅改缩进不产生改动区域；另一侧的真实改动照常自动采纳。
    #[test]
    fn trim_policy_ignores_indentation_only_change() {
        let base = lines(&["a", "  b", "c"]);
        let ours = lines(&["a", "      b", "c"]);
        let theirs = lines(&["a", "  b", "C"]);

        let exact = build_merge_regions(&base, &ours, &theirs);
        assert!(
            exact.iter().any(|r| r.kind == MergeRegionKind::AutoOurs),
            "逐字口径下缩进改动应是改动区"
        );

        let trimmed =
            build_merge_regions_with_policy(&base, &ours, &theirs, WhitespacePolicy::Trim);
        assert!(
            trimmed.iter().all(|r| r.kind != MergeRegionKind::AutoOurs),
            "Trim 口径下缩进改动不应成区: {:?}",
            trimmed.iter().map(|r| r.kind).collect::<Vec<_>>()
        );
        let merged = MergeFile {
            path: "f".into(),
            regions: trimmed,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 0);
        // 策略下未改动的行保留 Base 原文（缩进形态以 Base 为准）。
        assert_eq!(merged.render().unwrap(), "a\n  b\nC\n");
    }

    /// Ignore 策略：两侧把同一行改成内容相同、仅空白排布不同，
    /// 不判冲突；逐字口径下同一案例是冲突。
    #[test]
    fn ignore_policy_resolves_same_change_with_different_spacing() {
        let base = lines(&["x = 1", "end"]);
        let ours = lines(&["x  =  2", "end"]);
        let theirs = lines(&["x = 2", "end"]);

        let exact = MergeFile {
            path: "f".into(),
            regions: build_merge_regions(&base, &ours, &theirs),
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(exact.unresolved_count(), 1, "逐字口径下应为冲突");

        let ignored =
            build_merge_regions_with_policy(&base, &ours, &theirs, WhitespacePolicy::Ignore);
        let merged = MergeFile {
            path: "f".into(),
            regions: ignored,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 0, "Ignore 口径下不应判冲突");
        // 自动采纳取 Ours 的原文形态。
        assert_eq!(merged.render().unwrap(), "x  =  2\nend\n");
    }

    /// Trim 策略只豁免空白：两侧真实改动不同（哪怕一侧还顺手改了
    /// 空白）仍然是冲突。
    #[test]
    fn trim_policy_still_conflicts_on_real_double_change() {
        let base = lines(&["a", "value = 1", "c"]);
        let ours = lines(&["a", "value = 2", "c"]);
        let theirs = lines(&["a", "  value = 3  ", "c"]);

        let regions =
            build_merge_regions_with_policy(&base, &ours, &theirs, WhitespacePolicy::Trim);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 1);
        assert!(merged.render().is_none());
    }

    fn char_slice(text: &str, range: (usize, usize)) -> String {
        text.chars().skip(range.0).take(range.1 - range.0).collect()
    }

    /// 词级 diff：只改一个单词时应只标出那个词，而不是整行。
    #[test]
    fn word_edits_pinpoints_single_word_replacement() {
        let base = "let total = price * count;";
        let other = "let total = price * qty;";
        let edits = word_edits(base, other);
        assert_eq!(edits.len(), 1);
        assert_eq!(char_slice(base, edits[0].base), "count");
        assert_eq!(char_slice(other, edits[0].other), "qty");
    }

    /// 词级 diff：插入一个词是纯插入（Base 区间为空）。
    /// 插入区间会带上相邻一侧的一个空白词元（`x ` 或 ` x`）：
    /// 空白必须归属某一侧的变更区间，只标 `x` 不是合法对齐。
    #[test]
    fn word_edits_detects_inserted_word() {
        let base = "a b c";
        let other = "a b x c";
        let edits = word_edits(base, other);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].base.0, edits[0].base.1, "应为纯插入");
        let inserted = char_slice(other, edits[0].other);
        assert!(
            inserted == "x " || inserted == " x",
            "插入区间应是带一侧空白的 x，实际 {inserted:?}"
        );
    }

    /// 词级 diff：两处不相邻的单词改动是两处变更。
    #[test]
    fn word_edits_detects_two_separate_replacements() {
        let edits = word_edits("one two three four", "one TWO three FOUR");
        assert_eq!(edits.len(), 2);
        assert_eq!(char_slice("one two three four", edits[0].base), "two");
        assert_eq!(char_slice("one two three four", edits[1].base), "four");
    }

    /// 词级 diff：汉字逐字成元，改两个字只标出那两个字。
    #[test]
    fn word_edits_handles_chinese_text() {
        let base = "价格由系统决定";
        let other = "价格由人工决定";
        let edits = word_edits(base, other);
        assert_eq!(edits.len(), 1);
        assert_eq!(char_slice(base, edits[0].base), "系统");
        assert_eq!(char_slice(other, edits[0].other), "人工");
    }

    #[test]
    fn word_edits_empty_when_identical() {
        assert!(word_edits("same text", "same text").is_empty());
    }

    /// 相邻行双改：Ours 改第 2 行、Theirs 改紧挨着的第 3 行，
    /// 不是同一行，不判冲突，两处都自动采纳。
    #[test]
    fn adjacent_line_edits_on_both_sides_auto_merge() {
        let base = lines(&["1", "2", "3", "4"]);
        let ours = lines(&["1", "2-ours", "3", "4"]);
        let theirs = lines(&["1", "2", "3-theirs", "4"]);

        let regions = build_merge_regions(&base, &ours, &theirs);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 0, "相邻行双改不应判冲突");
        assert_eq!(merged.render().unwrap(), "1\n2-ours\n3-theirs\n4\n");
    }

    /// 单侧大段插入：Ours 在中间插入 50 行，Theirs 只改首行，
    /// 全部自动合并、零冲突，插入块保持完整不被切散。
    #[test]
    fn one_sided_bulk_insertion_auto_merges() {
        let base_rows: Vec<String> = (0..20).map(|i| format!("row-{i:02}")).collect();
        let mut ours_rows = base_rows.clone();
        let inserted: Vec<String> = (0..50).map(|i| format!("new-{i:02}")).collect();
        ours_rows.splice(10..10, inserted.iter().cloned());
        let mut theirs_rows = base_rows.clone();
        theirs_rows[0] = "row-00-theirs".to_string();

        let regions = build_merge_regions(
            &base_rows.join("\n"),
            &ours_rows.join("\n"),
            &theirs_rows.join("\n"),
        );
        let auto_ours: Vec<_> = regions
            .iter()
            .filter(|r| r.kind == MergeRegionKind::AutoOurs)
            .collect();
        assert_eq!(auto_ours.len(), 1, "插入应是一个完整自动区");
        assert_eq!(auto_ours[0].ours, inserted);

        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 0);
        let mut expected = ours_rows.clone();
        expected[0] = "row-00-theirs".to_string();
        assert_eq!(merged.render().unwrap(), expected.join("\n") + "\n");
    }

    /// 冲突区按侧取词级变更：两侧各自只改了一个词，
    /// 应分别标出各自改的词。
    #[test]
    fn region_inner_word_edits_per_side() {
        let regions = build_merge_regions(
            &lines(&["head", "the quick brown fox", "tail"]),
            &lines(&["head", "the fast brown fox", "tail"]),
            &lines(&["head", "the quick red fox", "tail"]),
        );
        let conflict = regions
            .iter()
            .find(|r| r.kind == MergeRegionKind::Conflict)
            .expect("应有冲突区");
        let ours_edits = conflict.inner_word_edits(MergeSide::Ours);
        assert_eq!(ours_edits.len(), 1);
        assert_eq!(
            char_slice("the quick brown fox", ours_edits[0].base),
            "quick"
        );
        assert_eq!(
            char_slice("the fast brown fox", ours_edits[0].other),
            "fast"
        );
        let theirs_edits = conflict.inner_word_edits(MergeSide::Theirs);
        assert_eq!(theirs_edits.len(), 1);
        assert_eq!(
            char_slice("the quick brown fox", theirs_edits[0].base),
            "brown"
        );
        assert_eq!(
            char_slice("the quick red fox", theirs_edits[0].other),
            "red"
        );
    }

    /// 已经停靠在空行旁的插入点保持不动（函数之间插入新函数）。
    #[test]
    fn fair_diff_keeps_insertion_that_already_docks_at_blank_line() {
        let base: Vec<String> = ["fn a() {", "}", "", "fn b() {", "}"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let other: Vec<String> = ["fn a() {", "}", "", "fn c() {", "}", "", "fn b() {", "}"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let edits = line_edits(&base, &other);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].base_start, 3);
        assert_eq!(edits[0].replacement, vec!["fn c() {", "}", ""]);
    }

    #[test]
    fn disjoint_edits_on_both_sides_auto_merge_without_conflict() {
        let base = lines(&["1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        let ours = lines(&["1", "2-ours", "3", "4", "5", "6", "7", "8-ours", "9"]);
        let theirs = lines(&["1", "2", "3", "4", "5-theirs", "6", "7", "8", "9"]);

        let regions = build_merge_regions(&base, &ours, &theirs);
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            ..MergeFile::default()
        };
        assert_eq!(merged.unresolved_count(), 0, "互不重叠的改动不应判为冲突");
        assert_eq!(
            merged.render().unwrap(),
            "1\n2-ours\n3\n4\n5-theirs\n6\n7\n8-ours\n9\n"
        );
    }

    #[test]
    fn bridging_overlap_merges_cluster_cleanly() {
        let base = lines(&["1", "2", "3", "4", "5"]);
        let ours = lines(&["1", "O2", "3", "O4", "5"]);
        let theirs = lines(&["1", "T2", "T3", "T4", "5"]);

        let regions = build_merge_regions(&base, &ours, &theirs);
        let conflicts: Vec<_> = regions
            .iter()
            .filter(|r| r.kind == MergeRegionKind::Conflict)
            .collect();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].base, vec!["2", "3", "4"]);
        assert_eq!(conflicts[0].ours, vec!["O2", "3", "O4"]);
        assert_eq!(conflicts[0].theirs, vec!["T2", "T3", "T4"]);
    }

    /// Modify/Delete：main 改文件、side 删文件 → 合并后 theirs（`:3:`）缺失。
    ///
    /// 旧实现会把这个「正常缺失」当成空内容静默处理，看起来「能用」但掩盖了
    /// 真实故障；新实现要明确区分缺失（`Ok(None)`）与真错误（`Err`），
    /// 并且 `merge_file` 必须能给出可解析的区域。
    #[test]
    fn modify_delete_conflict_has_missing_theirs_stage() {
        let repo = ConflictRepo::new("modify_delete");
        repo.write("f.txt", "one\ntwo\nthree\n");
        repo.commit_all("base");

        // side 删除该文件。
        repo.ok(&["switch", "-c", "side"]);
        repo.remove("f.txt");
        repo.commit_all("side deletes");

        // main 修改该文件。
        repo.ok(&["switch", "main"]);
        repo.write("f.txt", "one\nMAIN\nthree\n");
        repo.commit_all("main modifies");

        let merge = repo.raw(&["merge", "side"]);
        assert!(!merge.status.success(), "应当产生冲突");

        // 事实核对：base 与 ours 存在，theirs 缺失。
        assert!(repo.stage_exists(1, "f.txt"), ":1: 应存在");
        assert!(repo.stage_exists(2, "f.txt"), ":2: 应存在");
        assert!(!repo.stage_exists(3, "f.txt"), ":3: 应缺失");

        let mf = repo
            .open()
            .merge_file("f.txt")
            .expect("缺失 stage 不算错误");
        assert!(!mf.is_binary);
        assert!(!mf.regions.is_empty(), "应当解析出区域，实际 regions 为空");
        // ours 侧保留修改后的内容。
        let ours_lines: Vec<&str> = mf
            .regions
            .iter()
            .flat_map(|r| r.ours.iter())
            .map(String::as_str)
            .collect();
        assert!(ours_lines.contains(&"MAIN"), "ours 侧应含修改内容");

        // theirs 缺失 → 视为空，因此「一边改一边删」被判为冲突。
        assert!(
            mf.regions
                .iter()
                .any(|r| r.kind == MergeRegionKind::Conflict),
            "改/删应当是冲突区域: {:?}",
            mf.regions.iter().map(|r| r.kind).collect::<Vec<_>>()
        );
    }

    /// Delete/Modify（反向）：main 删文件、side 改文件 → ours（`:2:`）缺失。
    #[test]
    fn delete_modify_conflict_has_missing_ours_stage() {
        let repo = ConflictRepo::new("delete_modify");
        repo.write("f.txt", "alpha\nbeta\n");
        repo.commit_all("base");

        // side 修改该文件。
        repo.ok(&["switch", "-c", "side"]);
        repo.write("f.txt", "alpha\nSIDE\n");
        repo.commit_all("side modifies");

        // main 删除该文件。
        repo.ok(&["switch", "main"]);
        repo.remove("f.txt");
        repo.commit_all("main deletes");

        let merge = repo.raw(&["merge", "side"]);
        assert!(!merge.status.success(), "应当产生冲突");

        assert!(repo.stage_exists(1, "f.txt"), ":1: 应存在");
        assert!(!repo.stage_exists(2, "f.txt"), ":2: 应缺失");
        assert!(repo.stage_exists(3, "f.txt"), ":3: 应存在");

        let mf = repo
            .open()
            .merge_file("f.txt")
            .expect("缺失 stage 不算错误");
        assert!(!mf.is_binary);
        let theirs_lines: Vec<&str> = mf
            .regions
            .iter()
            .flat_map(|r| r.theirs.iter())
            .map(String::as_str)
            .collect();
        assert!(theirs_lines.contains(&"SIDE"), "theirs 侧应含修改内容");
        assert!(
            mf.regions
                .iter()
                .any(|r| r.kind == MergeRegionKind::Conflict),
            "删/改应当是冲突区域"
        );
    }

    /// Add/Add：两边各自新增同名不同内容 → 共同的 base（`:1:`）缺失。
    #[test]
    fn add_add_conflict_has_missing_base_stage() {
        let repo = ConflictRepo::new("add_add");
        repo.write("seed.txt", "seed\n");
        repo.commit_all("base");

        repo.ok(&["switch", "-c", "side"]);
        repo.write("both.txt", "theirs version\n");
        repo.commit_all("side adds");

        repo.ok(&["switch", "main"]);
        repo.write("both.txt", "ours version\n");
        repo.commit_all("main adds");

        let merge = repo.raw(&["merge", "side"]);
        assert!(!merge.status.success(), "应当产生冲突");

        assert!(
            !repo.stage_exists(1, "both.txt"),
            ":1: 应缺失（无共同祖先）"
        );
        assert!(repo.stage_exists(2, "both.txt"), ":2: 应存在");
        assert!(repo.stage_exists(3, "both.txt"), ":3: 应存在");

        let mf = repo
            .open()
            .merge_file("both.txt")
            .expect("缺失 base 不算错误");
        assert!(!mf.is_binary);
        // 空 base + 两边不同内容 → 整段冲突。
        assert!(
            mf.regions
                .iter()
                .any(|r| r.kind == MergeRegionKind::Conflict),
            "add/add 应当是冲突区域: {:?}",
            mf.regions.iter().map(|r| r.kind).collect::<Vec<_>>()
        );
        let ours_lines: Vec<&str> = mf
            .regions
            .iter()
            .flat_map(|r| r.ours.iter())
            .map(String::as_str)
            .collect();
        let theirs_lines: Vec<&str> = mf
            .regions
            .iter()
            .flat_map(|r| r.theirs.iter())
            .map(String::as_str)
            .collect();
        assert!(ours_lines.contains(&"ours version"));
        assert!(theirs_lines.contains(&"theirs version"));
    }

    /// 二进制冲突：不能 panic，也不能把二进制字节当文本行去合并。
    #[test]
    fn binary_conflict_reports_is_binary_without_panic() {
        let repo = ConflictRepo::new("binary");
        // 含 NUL 的字节序列：任何逐行文本处理都会在这里出问题。
        repo.write_bytes("blob.bin", &[0x00, 0x01, 0x02, b'a']);
        repo.commit_all("base binary");

        repo.ok(&["switch", "-c", "side"]);
        repo.write_bytes("blob.bin", &[0x00, 0xff, 0xfe, b't']);
        repo.commit_all("side binary");

        repo.ok(&["switch", "main"]);
        repo.write_bytes("blob.bin", &[0x00, b'o', b'u', b'r']);
        repo.commit_all("main binary");

        let merge = repo.raw(&["merge", "side"]);
        assert!(!merge.status.success(), "应当产生冲突");

        let mf = repo
            .open()
            .merge_file("blob.bin")
            .expect("二进制冲突不应报错");
        assert!(mf.is_binary, "含 NUL 字节应判定为二进制");
        assert!(
            mf.regions.is_empty(),
            "二进制不应产出文本区域: {:?}",
            mf.regions
        );
        // render 对空 regions 返回空串，不会 panic，也不会拼出损坏内容。
        assert_eq!(mf.render().as_deref(), Some(""));
    }

    /// 真实 git 报错文本的判定：缺失 stage 与真实故障必须区分开。
    #[test]
    fn missing_stage_error_classification() {
        // 真实 git 在 stage 缺失时的报错。
        assert!(is_missing_stage_error(
            "fatal: path 'f.txt' is in the index, but not at stage 3",
            3
        ));
        assert!(is_missing_stage_error(
            "fatal: path 'f.txt' exists on disk, but not in 'MERGE_HEAD'",
            3
        ));
        assert!(is_missing_stage_error(
            "fatal: path 'f.txt' does not exist in 'MERGE_HEAD'",
            3
        ));
        assert!(is_missing_stage_error(
            "fatal: Path 'f.txt' does not exist in 'HEAD'",
            1
        ));
        assert!(is_missing_stage_error(
            "fatal: path 'f.txt' does not exist (neither on disk nor in the index)",
            2
        ));

        // 报错点名的是**别的** stage → 当前 stage 的失败另有原因，必须是真错误。
        assert!(!is_missing_stage_error(
            "fatal: path 'f.txt' is in the index, but not at stage 3",
            1
        ));

        // 与 stage 无关的故障（仓库损坏、对象缺失）不能当成「缺失」。
        assert!(!is_missing_stage_error("fatal: bad object HEAD", 1));
        assert!(!is_missing_stage_error(
            "error: object file .git/objects/ab/cdef is empty",
            2
        ));
        assert!(!is_missing_stage_error("", 1));
    }

    /// 路径完全不存在时，三个 stage 都缺失 → 区域为空而不是报错。
    #[test]
    fn nonexistent_path_yields_empty_merge_file() {
        let repo = ConflictRepo::new("nonexistent");
        repo.write("a.txt", "a\n");
        repo.commit_all("base");

        let mf = repo
            .open()
            .merge_file("no-such-file.txt")
            .expect("不应报错");
        assert!(mf.regions.is_empty());
        assert!(!mf.is_binary);
        assert_eq!(mf.unresolved_count(), 0);
    }

    #[test]
    fn resolve_merge_real_repo_and_preserves_trailing_space() {
        let dir = std::env::temp_dir().join(format!("flint_merge_real_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(run_git(&["init", "-b", "main"]).status.success());
        assert!(run_git(&["config", "user.email", "t@flint.invalid"])
            .status
            .success());
        assert!(run_git(&["config", "user.name", "T"]).status.success());
        assert!(run_git(&["config", "commit.gpgsign", "false"])
            .status
            .success());

        std::fs::write(dir.join("c.txt"), "top\nmid\ntail  ").unwrap();
        assert!(run_git(&["add", "-A"]).status.success());
        assert!(run_git(&["commit", "-m", "base"]).status.success());

        assert!(run_git(&["switch", "-c", "side"]).status.success());
        std::fs::write(dir.join("c.txt"), "top\nside\ntail  ").unwrap();
        assert!(run_git(&["add", "-A"]).status.success());
        assert!(run_git(&["commit", "-m", "side"]).status.success());

        assert!(run_git(&["switch", "main"]).status.success());
        std::fs::write(dir.join("c.txt"), "top\nmain\ntail  ").unwrap();
        assert!(run_git(&["add", "-A"]).status.success());
        assert!(run_git(&["commit", "-m", "main"]).status.success());

        let merge_out = run_git(&["merge", "side"]);
        assert!(!merge_out.status.success(), "expected merge conflict");

        let repo = GitRepo::open(&dir).unwrap();
        let mut mf = repo.merge_file("c.txt").unwrap();
        assert_eq!(mf.unresolved_count(), 1);
        // 尾随空格在 read_stage 中不应被 trim_end 吃掉。
        assert_eq!(mf.regions.last().unwrap().ours, vec!["tail  "]);

        mf.accept_all(true);
        let rendered = mf.render().unwrap();
        repo.resolve_merge("c.txt", &rendered).unwrap();
        assert_eq!(repo.status().unwrap().conflicted_count(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_merge_rejects_path_traversal_and_absolute_paths() {
        let repo_dir = ConflictRepo::new("resolve_traversal");
        repo_dir.write("a.txt", "a\n");
        repo_dir.commit_all("init");
        let repo = repo_dir.open();

        assert!(repo.resolve_merge("../escape.txt", "x").is_err());
        assert!(repo.resolve_merge("sub/../../escape.txt", "x").is_err());
        assert!(repo.resolve_merge("/tmp/escape.txt", "x").is_err());
        assert!(repo.resolve_merge("", "x").is_err());
    }

    #[test]
    fn render_preserves_crlf_and_missing_final_newline() {
        let regions = build_merge_regions("a\r\nb\r\nc", "a\r\nX\r\nc", "a\r\nb\r\nc");
        let merged = MergeFile {
            path: "f".into(),
            regions,
            is_binary: false,
            line_ending: "\r\n".into(),
            final_newline: false,
        };
        assert_eq!(merged.render().unwrap(), "a\r\nX\r\nc");
    }
}
