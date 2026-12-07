//! 不透明、带作用域的逆向锚点。并非权限凭据，由调用方重新检查 Thread 读取权限。

use mai_protocol::AgentId;
use mai_sessions::TimelineWindow;

use super::invalid;
use crate::Result;

#[derive(Clone, Copy)]
pub(super) struct Anchor {
    pub sequence: u64,
    /// 为零时排除整个 effect；其余为 effect 内排他片段位置。
    pub position: usize,
}

#[derive(Clone, Copy)]
pub(super) struct Before {
    pub cut: u64,
    pub anchor: Anchor,
}

impl Anchor {
    pub fn parse_detail(id: AgentId, token: &str) -> Result<Self> {
        let [sequence, position] = split(id, token)?;
        parse_anchor(sequence, position)
    }
}

impl Before {
    pub fn parse(id: AgentId, token: &str) -> Result<Self> {
        let [cut, sequence, position] = split(id, token)?;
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

    pub fn encode(self, id: AgentId) -> String {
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

fn split<const N: usize>(id: AgentId, token: &str) -> Result<[&str; N]> {
    if token.len() > 128 {
        return Err(invalid("无效的时间线游标"));
    }
    let mut parts = token.split('.');
    let error = || invalid("无效的时间线游标或 Thread 归属");
    if parts.next() != Some("v1") || parts.next() != Some(id.to_string().as_str()) {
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

fn parse_anchor(sequence: &str, position: &str) -> Result<Anchor> {
    let error = || invalid("无效的时间线锚点");
    let sequence = sequence.parse::<u64>().map_err(|_| error())?;
    let position = position.parse::<usize>().map_err(|_| error())?;
    if sequence == 0 || sequence > i64::MAX as u64 {
        return Err(error());
    }
    Ok(Anchor { sequence, position })
}
