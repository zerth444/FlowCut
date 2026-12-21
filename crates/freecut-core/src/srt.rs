//! Strict, bounded UTF-8 SRT import/export. Markup is never interpreted.
use crate::captions::{Cue, MAX_CUE_MS, MAX_CUES, MAX_SRT_BYTES};
use std::fmt::Write;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("SRT, строка {line}: {reason}")]
pub struct SrtError {
    pub line: usize,
    pub reason: String,
}

pub fn parse(input: &[u8]) -> Result<Vec<Cue>, SrtError> {
    let error = |line, reason: &str| SrtError {
        line,
        reason: reason.into(),
    };
    if input.len() > MAX_SRT_BYTES {
        return Err(error(1, "файл больше 8 МБ"));
    }
    let input = std::str::from_utf8(input).map_err(|e| {
        let line = input[..e.valid_up_to()]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        error(line, "ожидается UTF-8")
    })?;
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut cues = Vec::new();
    let mut lines = input.lines().enumerate().peekable();
    while let Some((mut line, mut timing)) = lines.next() {
        if timing.trim().is_empty() {
            continue;
        }
        if timing.trim().bytes().all(|b| b.is_ascii_digit()) {
            (line, timing) = lines
                .next()
                .ok_or_else(|| error(line + 2, "пропущен тайминг после номера блока"))?;
        }
        let (start, end) = timing
            .split_once("-->")
            .ok_or_else(|| error(line + 1, "ожидается «00:00:00,000 --> 00:00:00,000»"))?;
        let a = timestamp(start.trim()).ok_or_else(|| error(line + 1, "неверное время начала"))?;
        let b = timestamp(end.trim()).ok_or_else(|| error(line + 1, "неверное время окончания"))?;
        if a >= b {
            return Err(error(line + 1, "конец должен быть позже начала"));
        }
        let mut text = String::new();
        while let Some((_, body)) = lines.next_if(|(_, body)| !body.trim().is_empty()) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(body);
        }
        cues.push(Cue::new(a, b, &text).map_err(|e| error(line + 2, &e.to_string()))?);
        if cues.len() > MAX_CUES {
            return Err(error(line + 1, "слишком много блоков"));
        }
    }
    if cues.is_empty() {
        return Err(error(1, "нет блоков субтитров"));
    }
    cues.sort_by_key(|c| c.start_ms);
    Ok(cues)
}

fn timestamp(s: &str) -> Option<u64> {
    let (h, rest) = s.split_once(':')?;
    let (m, rest) = rest.split_once(':')?;
    let (secs, ms) = rest.split_once([',', '.'])?;
    if h.is_empty()
        || h.len() > 2
        || m.len() != 2
        || secs.len() != 2
        || ms.len() != 3
        || ![h, m, secs, ms]
            .into_iter()
            .all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let (h, m, s, ms) = (
        h.parse::<u64>().ok()?,
        m.parse::<u64>().ok()?,
        secs.parse::<u64>().ok()?,
        ms.parse::<u64>().ok()?,
    );
    if m >= 60 || s >= 60 {
        return None;
    }
    let total = h * 3_600_000 + m * 60_000 + s * 1_000 + ms;
    (total <= MAX_CUE_MS).then_some(total)
}

pub fn format_time(ms: u64) -> String {
    let h = ms / 3_600_000;
    let m = (ms / 60_000) % 60;
    let s = (ms / 1_000) % 60;
    format!("{h:02}:{m:02}:{s:02},{:03}", ms % 1_000)
}

pub fn write<'a>(cues: impl IntoIterator<Item = &'a Cue>) -> String {
    let mut cues: Vec<_> = cues.into_iter().collect();
    cues.sort_by_key(|c| c.start_ms);
    let mut out = String::new();
    for (i, cue) in cues.into_iter().enumerate() {
        let _ = write!(
            out,
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            i + 1,
            format_time(cue.start_ms),
            format_time(cue.end_ms),
            cue.text.replace('\n', "\r\n")
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bom_optional_index_overlap_cyrillic_hours_and_roundtrip() -> Result<(), SrtError> {
        let src = "\u{feff}9\r\n01:02:03,005 --> 01:02:04,700\r\nПривет\r\nмир {{} & <b>текст</b>\r\n\r\n01:02:03.005 --> 01:02:03,115\nДва\n";
        let a = parse(src.as_bytes())?;
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].start_ms, 3_723_005);
        assert_eq!(a[0].text, "Привет\nмир {{} & <b>текст</b>");
        assert_eq!(a[1].text, "Два");
        let b = parse(write(&a).as_bytes())?;
        for (x, y) in a.iter().zip(b) {
            assert_eq!(
                (x.start_ms, x.end_ms, &x.text),
                (y.start_ms, y.end_ms, &y.text)
            );
        }
        Ok(())
    }
    #[test]
    fn bad_timing_points_to_line_and_never_returns_partial() {
        let original =
            b"1\n00:00:00,001 --> 00:00:00,005\nok\n\n2\n00:00:60,000 --> 00:00:00,010\noops";
        assert_eq!(parse(original).err().map(|e| e.line), Some(6));
        assert_eq!(
            parse(b"00:00:00,005 --> 00:00:00,005\nx")
                .err()
                .map(|e| e.line),
            Some(1)
        );
        assert_eq!(parse(b"1\n\xff").err().map(|e| e.line), Some(2));
    }
}
