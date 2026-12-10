//! 不透明、带作用域的逆向锚点、工作组边界令牌与详情令牌。
//! 并非权限凭据，由调用方重新检查 Thread / Review 读取权限。

use mai_sessions::TimelineWindow;

use super::invalid;
use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    pub sequence: u64,
    /// 为零时排除整个 effect；其余为 effect 内排他片段位置（1-based）。
    pub position: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Before {
    pub cut: u64,
    pub anchor: Anchor,
}

impl Before {
    pub fn parse(id: &str, token: &str) -> Result<Self> {
        let [cut, sequence, position] = split("v1", id, token)?;
        let cut = cut
            .parse::<u64>()
            .map_err(|_| invalid("无效的时间线切面"))?;
        let anchor = parse_anchor(sequence, position)?;
        if anchor.sequence > cut
            || cut > i64::MAX as u64
            || (anchor.sequence == 1 && anchor.position <= 1)
        {
            return Err(invalid("时间线游标超出切面或没有更早位置"));
        }
        Ok(Self { cut, anchor })
    }

    pub fn encode(self, id: &str) -> String {
        format!(
            "v1.{id}.{}.{}.{}",
            self.cut, self.anchor.sequence, self.anchor.position
        )
    }

    pub fn window(self) -> TimelineWindow {
        TimelineWindow::AtCut {
            cut: self.cut,
            upper_inclusive: self.anchor.sequence - u64::from(self.anchor.position == 0),
        }
    }
}

/// L2 工作组范围令牌：锁定切面与闭区间 `[from, to]`（position 为 0 表示整条 sequence）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GroupRef {
    pub cut: u64,
    pub from_sequence: u64,
    pub from_position: usize,
    pub to_sequence: u64,
    pub to_position: usize,
}

impl GroupRef {
    pub fn encode(self, scope: &str) -> String {
        format!(
            "v2.{scope}.{}.{}.{}.{}.{}",
            self.cut, self.from_sequence, self.from_position, self.to_sequence, self.to_position
        )
    }

    pub fn parse(scope: &str, token: &str) -> Result<Self> {
        let [cut, from_seq, from_pos, to_seq, to_pos] = split("v2", scope, token)?;
        let cut = parse_seq(cut)?;
        let from_sequence = parse_seq(from_seq)?;
        let from_position = from_pos
            .parse::<usize>()
            .map_err(|_| invalid("无效的工作组起始位置"))?;
        let to_sequence = parse_seq(to_seq)?;
        let to_position = to_pos
            .parse::<usize>()
            .map_err(|_| invalid("无效的工作组结束位置"))?;
        if from_sequence > to_sequence
            || to_sequence > cut
            || (from_sequence == to_sequence
                && from_position > 0
                && to_position > 0
                && from_position > to_position)
        {
            return Err(invalid("无效的工作组范围"));
        }
        Ok(Self {
            cut,
            from_sequence,
            from_position,
            to_sequence,
            to_position,
        })
    }

    pub fn includes(self, sequence: u64, position: usize) -> bool {
        if sequence < self.from_sequence || sequence > self.to_sequence {
            return false;
        }
        if sequence == self.from_sequence && self.from_position > 0 && position < self.from_position
        {
            return false;
        }
        if sequence == self.to_sequence && self.to_position > 0 && position > self.to_position {
            return false;
        }
        true
    }
}

/// L3 详情令牌：精确定位截断正文、超大延后 effect 或单次工具调用的起止片段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DetailRef {
    Text {
        sequence: u64,
        position: usize,
    },
    Deferred {
        sequence: u64,
    },
    Tool {
        start_sequence: u64,
        start_position: usize,
        end_sequence: u64,
        end_position: usize,
    },
}

impl DetailRef {
    pub fn encode(self, scope: &str) -> String {
        match self {
            Self::Text { sequence, position } => format!("v2.{scope}.text.{sequence}.{position}"),
            Self::Deferred { sequence } => format!("v2.{scope}.deferred.{sequence}"),
            Self::Tool {
                start_sequence,
                start_position,
                end_sequence,
                end_position,
            } => format!(
                "v2.{scope}.tool.{start_sequence}.{start_position}.{end_sequence}.{end_position}"
            ),
        }
    }

    pub fn parse(scope: &str, token: &str) -> Result<Self> {
        if token.len() > 256 {
            return Err(invalid("无效的时间线详情令牌"));
        }
        let mut parts = token.split('.');
        let error = || invalid("无效的时间线详情令牌或归属");
        if parts.next() != Some("v2") || parts.next() != Some(scope) {
            return Err(error());
        }
        let kind = parts.next().ok_or_else(error)?;
        let parsed = match kind {
            "text" => {
                let sequence = parse_seq(parts.next().ok_or_else(error)?)?;
                let position = parts
                    .next()
                    .ok_or_else(error)?
                    .parse::<usize>()
                    .ok()
                    .filter(|pos| *pos > 0)
                    .ok_or_else(error)?;
                Self::Text { sequence, position }
            }
            "deferred" => {
                let sequence = parse_seq(parts.next().ok_or_else(error)?)?;
                Self::Deferred { sequence }
            }
            "tool" => {
                let start_sequence = parse_optional_seq(parts.next().ok_or_else(error)?)?;
                let start_position = parts
                    .next()
                    .ok_or_else(error)?
                    .parse::<usize>()
                    .map_err(|_| error())?;
                let end_sequence = parse_optional_seq(parts.next().ok_or_else(error)?)?;
                let end_position = parts
                    .next()
                    .ok_or_else(error)?
                    .parse::<usize>()
                    .map_err(|_| error())?;
                if (start_sequence == 0) != (start_position == 0)
                    || (end_sequence == 0) != (end_position == 0)
                    || (start_sequence == 0 && end_sequence == 0)
                {
                    return Err(error());
                }
                Self::Tool {
                    start_sequence,
                    start_position,
                    end_sequence,
                    end_position,
                }
            }
            _ => return Err(error()),
        };
        if parts.next().is_some() {
            return Err(error());
        }
        Ok(parsed)
    }
}

fn split<'a, const N: usize>(version: &str, id: &str, token: &'a str) -> Result<[&'a str; N]> {
    if token.len() > 256 {
        return Err(invalid("无效的时间线游标"));
    }
    let mut parts = token.split('.');
    let error = || invalid("无效的时间线游标或 Thread 归属");
    if parts.next() != Some(version) || parts.next() != Some(id) {
        return Err(error());
    }
    let mut fields = [""; N];
    for field in &mut fields {
        *field = parts.next().ok_or_else(error)?;
    }
    if parts.next().is_some() {
        return Err(error());
    }
    Ok(fields)
}

fn parse_seq(value: &str) -> Result<u64> {
    let seq = value
        .parse::<u64>()
        .map_err(|_| invalid("无效的时间线序号"))?;
    if seq == 0 || seq > i64::MAX as u64 {
        return Err(invalid("无效的时间线序号"));
    }
    Ok(seq)
}

fn parse_optional_seq(value: &str) -> Result<u64> {
    let seq = value
        .parse::<u64>()
        .map_err(|_| invalid("无效的时间线序号"))?;
    if seq > i64::MAX as u64 {
        return Err(invalid("无效的时间线序号"));
    }
    Ok(seq)
}

fn parse_anchor(sequence: &str, position: &str) -> Result<Anchor> {
    let sequence = parse_seq(sequence)?;
    let position = position
        .parse::<usize>()
        .map_err(|_| invalid("无效的时间线锚点"))?;
    Ok(Anchor { sequence, position })
}

/// 刷新游标保留来源代；与订阅重连游标无关。
pub(super) struct Refresh;

impl Refresh {
    pub fn encode(scope: &str, generation: &str, frontier: u64) -> String {
        format!("v2.{scope}.{generation}.{frontier}")
    }

    pub fn parse<'a>(scope: &str, token: &'a str) -> Result<(&'a str, u64)> {
        let error = || invalid("无效的时间线刷新游标或来源归属");
        let mut parts = token.split('.');
        if token.len() > 256 || parts.next() != Some("v2") || parts.next() != Some(scope) {
            return Err(error());
        }
        let generation = parts
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(error)?;
        let frontier = parts
            .next()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value <= i64::MAX as u64)
            .ok_or_else(error)?;
        if parts.next().is_some() {
            return Err(error());
        }
        Ok((generation, frontier))
    }
}
