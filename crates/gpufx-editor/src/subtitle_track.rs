//! Subtitle tracks without a window: the cues of an SRT file as clip times, and a track back as
//! an SRT file. The editor turns each cue into one text clip (see
//! [`crate::editor::EditorState::import_subtitles`]); the start, end and text of the clip are the
//! cue, which is all a later word-by-word timing needs.

use std::fmt;

use engine::{parse_srt, write_srt, SrtWarning, SrtWarningKind, Time, Track};

use crate::subtitle_style_install::SubtitleLayout;

/// Where subtitles without a style go: centred near the bottom, at most 90% of the width.
pub const DEFAULT_SUBTITLE_LAYOUT: SubtitleLayout = SubtitleLayout { anchor_y: 0.88, max_width: 0.9, max_lines: 2 };

/// One cue as it becomes a clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueSpan {
    pub start: Time,
    pub end: Time,
    pub text: String,
}

/// Something about a cue of the file: why it was left out, or how it was changed to fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CueNote {
    /// What the SRT reader said.
    Srt(SrtWarning),
    /// The cue at `line` ran into the next one and was cut where that one starts.
    Shortened { line: usize },
    /// The cue at `line` starts with or inside an earlier one that could not be cut; it is left out.
    Overlapping { line: usize },
}

impl CueNote {
    /// Whether the cue it is about is not on the track.
    pub fn skipped(&self) -> bool {
        match self {
            Self::Srt(warning) => warning.kind != SrtWarningKind::BadNumber,
            Self::Shortened { .. } => false,
            Self::Overlapping { .. } => true,
        }
    }
}

impl fmt::Display for CueNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Srt(warning) => warning.fmt(f),
            Self::Shortened { line } => write!(f, "line {line}: the cue overlaps the next one and was cut where it starts"),
            Self::Overlapping { line } => write!(f, "line {line}: the cue overlaps another one and would show for less than a frame, skipped"),
        }
    }
}

/// The cues of `srt` as clip times that do not overlap, in time order, and the notes about it.
///
/// A track cannot hold two clips at once, so a cue that runs into the next is cut where the next
/// starts, and a cue starting at the same time as an earlier one is left out. A cue that this
/// would leave shorter than `shortest` (one output frame) is left out too, for it would never show.
pub fn cue_spans(srt: &str, shortest: Time) -> (Vec<CueSpan>, Vec<CueNote>) {
    let document = parse_srt(srt);
    let mut notes: Vec<CueNote> = document.warnings.into_iter().map(CueNote::Srt).collect();
    let mut cues = document.cues;
    cues.sort_by_key(|cue| cue.start);
    let mut spans: Vec<(CueSpan, usize)> = Vec::with_capacity(cues.len());
    for cue in cues {
        if let Some((previous, line)) = spans.last_mut() {
            if cue.start < previous.end {
                if cue.start.saturating_sub(previous.start) >= shortest.max(Time::from_ticks(1)) {
                    previous.end = cue.start;
                    notes.push(CueNote::Shortened { line: *line });
                } else if cue.start > previous.start {
                    // Cut where this one starts, the earlier cue would be shorter than a frame.
                    notes.push(CueNote::Overlapping { line: *line });
                    spans.pop();
                } else {
                    notes.push(CueNote::Overlapping { line: cue.line });
                    continue;
                }
            }
        }
        spans.push((CueSpan { start: cue.start, end: cue.end, text: cue.text }, cue.line));
    }
    (spans.into_iter().map(|(span, _)| span).collect(), notes)
}

/// One word with its time, as a speech recogniser gives it: on the timeline, in ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordIn {
    pub text: String,
    pub start: Time,
    pub end: Time,
}

/// One segment (a sentence) of a recognised speech: its span, and its words when it has them.
/// Without words its `text` is shown for the whole span, with the words sharing it by characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentIn {
    pub start: Time,
    pub end: Time,
    pub text: Option<String>,
    pub words: Vec<WordIn>,
}

/// How [`word_cues`] cuts the words of a segment into clips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordLimits {
    /// A line is broken before the word that would make it longer than this many characters
    /// (a word longer than that is a line of its own); no breaking when absent.
    pub max_chars_per_line: Option<usize>,
    /// A clip holds at most this many words; no limit when absent.
    pub max_words_per_clip: Option<usize>,
    /// A clip holds at most this many lines (the layout's `max_lines` of the style).
    pub max_lines: usize,
}

/// One clip made of words: from the start of its first word to the end of its last. `words` are
/// timed from the start of the clip, as [`engine::KaraokeWord`] counts them; empty for a segment
/// given as text only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordCue {
    pub start: Time,
    pub end: Time,
    pub text: String,
    pub words: Vec<engine::KaraokeWord>,
    /// The segment it came from.
    pub segment: usize,
}

/// What [`word_cues`] made: the clips in time order, and how many words had their start moved
/// to the end of the word before (a recogniser's words overlap by a few milliseconds).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WordCues {
    pub cues: Vec<WordCue>,
    pub adjusted: usize,
}

/// The clips of `segments`, which must be in time order, inside `0..length`, and whose words are
/// inside their segment and in order. A clip never crosses the end of a segment. The message says
/// which segment or word is wrong.
pub fn word_cues(segments: &[SegmentIn], limits: WordLimits, length: Time) -> Result<WordCues, String> {
    let mut made = WordCues::default();
    let mut previous_end = Time::ZERO;
    for (index, segment) in segments.iter().enumerate() {
        if segment.start < Time::ZERO || segment.end <= segment.start {
            return Err(format!("segments[{index}] must start at 0 or later and end after it starts"));
        }
        if segment.end > length {
            return Err(format!("segments[{index}] ends at {} ticks, after the end of the project at {}", segment.end.ticks(), length.ticks()));
        }
        if segment.start < previous_end {
            return Err(format!("segments[{index}] starts at {} ticks, before the segment before it ends at {}", segment.start.ticks(), previous_end.ticks()));
        }
        previous_end = segment.end;
        if segment.words.is_empty() {
            let text = segment.text.as_deref().map(str::trim).unwrap_or_default();
            if text.is_empty() {
                return Err(format!("segments[{index}] has no words and no text"));
            }
            made.cues.push(WordCue { start: segment.start, end: segment.end, text: text.to_owned(), words: Vec::new(), segment: index });
            continue;
        }
        let words = checked_words(index, segment, &mut made.adjusted)?;
        let mut group: Vec<Vec<&WordIn>> = Vec::new();
        let mut count = 0usize;
        for word in &words {
            let chars = word.text.chars().count();
            let breaks_line = |line: &Vec<&WordIn>| limits.max_chars_per_line.is_some_and(|max| line.iter().map(|word| word.text.chars().count() + 1).sum::<usize>() + chars > max);
            let mut flush = limits.max_words_per_clip.is_some_and(|max| count >= max.max(1));
            let mut new_line = group.is_empty();
            if !flush && !new_line && group.last().is_some_and(breaks_line) {
                new_line = true;
                flush = group.len() >= limits.max_lines.max(1);
            }
            if flush {
                made.cues.push(clip_of(&group, index));
                group.clear();
                count = 0;
                new_line = true;
            }
            if new_line {
                group.push(Vec::new());
            }
            group.last_mut().expect("a line").push(word);
            count += 1;
        }
        if !group.is_empty() {
            made.cues.push(clip_of(&group, index));
        }
    }
    Ok(made)
}

/// The words of `segment` with the overlap between neighbours taken out.
fn checked_words(index: usize, segment: &SegmentIn, adjusted: &mut usize) -> Result<Vec<WordIn>, String> {
    let mut words: Vec<WordIn> = Vec::with_capacity(segment.words.len());
    for (number, word) in segment.words.iter().enumerate() {
        let name = format!("segments[{index}].words[{number}]");
        let text = word.text.trim();
        if text.is_empty() {
            return Err(format!("{name}.text is empty"));
        }
        if text.chars().any(char::is_whitespace) {
            return Err(format!("{name}.text {text:?} holds a space; one word each, with its own time"));
        }
        if word.end <= word.start {
            return Err(format!("{name} must end after it starts"));
        }
        if word.start < segment.start || word.end > segment.end {
            return Err(format!("{name} ({}..{} ticks) is not inside its segment ({}..{})", word.start.ticks(), word.end.ticks(), segment.start.ticks(), segment.end.ticks()));
        }
        let mut start = word.start;
        if let Some(before) = words.last() {
            if word.start < before.start {
                return Err(format!("{name} starts at {} ticks, before the word before it starts at {}", word.start.ticks(), before.start.ticks()));
            }
            if word.start < before.end {
                start = before.end;
                if word.end <= start {
                    return Err(format!("{name} lies inside the word before it"));
                }
                *adjusted += 1;
            }
        }
        words.push(WordIn { text: text.to_owned(), start, end: word.end });
    }
    Ok(words)
}

fn clip_of(lines: &[Vec<&WordIn>], segment: usize) -> WordCue {
    let words: Vec<&&WordIn> = lines.iter().flatten().collect();
    let start = words[0].start;
    let end = words[words.len() - 1].end;
    let text = lines.iter().map(|line| line.iter().map(|word| word.text.as_str()).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n");
    let words = words.iter().map(|word| engine::KaraokeWord { start: word.start.saturating_sub(start), end: word.end.saturating_sub(start), emphasis: false }).collect();
    WordCue { start, end, text, words, segment }
}

/// The text clips of `track` as an SRT file, in time order. Clips that are not texts are left out.
pub fn track_srt(track: &Track) -> String {
    let mut clips: Vec<_> = track.clips.iter().filter_map(|clip| Some((clip.start, clip.start.saturating_add(clip.duration), clip.text.as_ref()?.content.as_str()))).collect();
    clips.sort_by_key(|clip| clip.0);
    write_srt(clips)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{text_clip, TextContent, TrackKind};

    fn ms(millis: i64) -> Time {
        Time::from_ticks(millis * 90)
    }

    #[test]
    fn overlapping_cues_are_cut_or_left_out() {
        let srt = "1\n00:00:01,000 --> 00:00:03,000\nA\n\n2\n00:00:02,000 --> 00:00:04,000\nB\n\n3\n00:00:02,000 --> 00:00:05,000\nC\n\n4\n00:00:00,000 --> 00:00:00,500\nD\n";
        let (spans, notes) = cue_spans(srt, ms(1));
        let got: Vec<(Time, Time, &str)> = spans.iter().map(|span| (span.start, span.end, span.text.as_str())).collect();
        assert_eq!(got, vec![(ms(0), ms(500), "D"), (ms(1000), ms(2000), "A"), (ms(2000), ms(4000), "B")]);
        assert_eq!(notes, vec![CueNote::Shortened { line: 2 }, CueNote::Overlapping { line: 10 }]);
        assert!(!notes[0].skipped() && notes[1].skipped());
    }

    #[test]
    fn a_cue_cut_to_less_than_a_frame_is_left_out() {
        // 30 fps: A would be cut to 10 ms by B, so it never shows a frame and is left out.
        let srt = "1\n00:00:01,000 --> 00:00:03,000\nA\n\n2\n00:00:01,010 --> 00:00:04,000\nB\n";
        let (spans, notes) = cue_spans(srt, ms(33));
        let got: Vec<(Time, Time, &str)> = spans.iter().map(|span| (span.start, span.end, span.text.as_str())).collect();
        assert_eq!(got, vec![(ms(1010), ms(4000), "B")]);
        assert_eq!(notes, vec![CueNote::Overlapping { line: 2 }]);
        assert!(notes[0].skipped());
        let (spans, _) = cue_spans(srt, ms(5));
        assert_eq!(spans.len(), 2, "a cut that still holds a frame stays");
    }

    fn word(text: &str, start: i64, end: i64) -> WordIn {
        WordIn { text: text.to_owned(), start: ms(start), end: ms(end) }
    }

    fn segment(start: i64, end: i64, words: Vec<WordIn>) -> SegmentIn {
        SegmentIn { start: ms(start), end: ms(end), text: None, words }
    }

    const LIMITS: WordLimits = WordLimits { max_chars_per_line: None, max_words_per_clip: None, max_lines: 2 };

    #[test]
    fn a_segment_is_one_clip_with_its_words_timed_from_the_clip_start() {
        let segments = [segment(900, 3000, vec![word("Hello", 1000, 1500), word("big", 1600, 2000), word("world", 2000, 2800)])];
        let made = word_cues(&segments, LIMITS, ms(10_000)).unwrap();
        assert_eq!(made.cues.len(), 1);
        let cue = &made.cues[0];
        assert_eq!((cue.start, cue.end, cue.text.as_str()), (ms(1000), ms(2800), "Hello big world"));
        let times: Vec<(Time, Time)> = cue.words.iter().map(|word| (word.start, word.end)).collect();
        assert_eq!(times, vec![(ms(0), ms(500)), (ms(600), ms(1000)), (ms(1000), ms(1800))]);
    }

    #[test]
    fn clips_split_by_words_and_by_lines_and_never_cross_a_segment() {
        let words: Vec<WordIn> = (0..5).map(|n| word("ab", n * 100, n * 100 + 90)).collect();
        let segments = [segment(0, 500, words), segment(600, 800, vec![word("cd", 600, 700)])];
        let by_words = word_cues(&segments, WordLimits { max_words_per_clip: Some(2), ..LIMITS }, ms(1000)).unwrap();
        let texts: Vec<&str> = by_words.cues.iter().map(|cue| cue.text.as_str()).collect();
        assert_eq!(texts, vec!["ab ab", "ab ab", "ab", "cd"]);
        assert_eq!(by_words.cues.iter().map(|cue| cue.segment).collect::<Vec<_>>(), vec![0, 0, 0, 1]);
        // "ab ab" is 5 characters: a 5 limit holds two words a line, two lines a clip.
        let by_chars = word_cues(&segments, WordLimits { max_chars_per_line: Some(5), ..LIMITS }, ms(1000)).unwrap();
        let texts: Vec<&str> = by_chars.cues.iter().map(|cue| cue.text.as_str()).collect();
        assert_eq!(texts, vec!["ab ab\nab ab", "ab", "cd"]);
        assert_eq!(by_chars.cues[0].words.len(), 4, "a line break is not a word");
        let one_line = word_cues(&segments, WordLimits { max_chars_per_line: Some(5), max_lines: 1, ..LIMITS }, ms(1000)).unwrap();
        assert_eq!(one_line.cues.len(), 4);
    }

    #[test]
    fn a_segment_without_words_keeps_its_text_and_overlapping_words_are_moved() {
        let text_only = SegmentIn { start: ms(0), end: ms(1000), text: Some(" Hi there ".to_owned()), words: Vec::new() };
        let overlapping = segment(2000, 3000, vec![word("a", 2000, 2500), word("b", 2490, 3000)]);
        let made = word_cues(&[text_only, overlapping], LIMITS, ms(5000)).unwrap();
        assert_eq!((made.cues[0].text.as_str(), made.cues[0].words.len()), ("Hi there", 0));
        assert_eq!(made.adjusted, 1);
        assert_eq!(made.cues[1].words[1].start, ms(500));
    }

    #[test]
    fn times_that_do_not_hold_are_named() {
        let check = |segments: &[SegmentIn]| word_cues(segments, LIMITS, ms(5000)).unwrap_err();
        assert!(check(&[segment(0, 6000, vec![word("a", 0, 10)])]).contains("segments[0] ends"));
        assert!(check(&[segment(100, 200, vec![word("a", 100, 150)]), segment(150, 300, vec![word("b", 150, 160)])]).contains("segments[1] starts"));
        assert!(check(&[segment(0, 100, vec![word("a", 0, 50), word("b", 40, 60), word("c", 30, 90)])]).contains("segments[0].words[2] starts"));
        assert!(check(&[segment(0, 100, vec![word("a", 0, 50), word("b", 10, 40)])]).contains("inside the word before"));
        assert!(check(&[segment(10, 100, vec![word("a", 5, 50)])]).contains("not inside its segment"));
        assert!(check(&[segment(0, 100, vec![word("a", 20, 20)])]).contains("end after it starts"));
        assert!(check(&[segment(0, 100, vec![word("a b", 0, 20)])]).contains("holds a space"));
        assert!(check(&[segment(0, 100, vec![word(" ", 0, 20)])]).contains("empty"));
        assert!(check(&[segment(0, 100, Vec::new())]).contains("no words and no text"));
    }

    #[test]
    fn a_track_writes_back_its_texts_in_order() {
        let mut track = Track { origin: Default::default(), kind: TrackKind::Video, clips: Vec::new(), transitions: Vec::new(), locked: false, hidden: false, subtitle: None };
        track.clips.push(text_clip(ms(3000), ms(1000), TextContent::new("Two\nlines", 0.05)));
        track.clips.push(text_clip(ms(1000), ms(1500), TextContent::new("One", 0.05)));
        track.clips.push(engine::Clip { text: None, source: "a.mp4".to_owned(), ..text_clip(ms(5000), ms(1000), TextContent::new("x", 0.05)) });
        let srt = track_srt(&track);
        assert_eq!(srt, "1\r\n00:00:01,000 --> 00:00:02,500\r\nOne\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nTwo\r\nlines\r\n\r\n");
        let (spans, notes) = cue_spans(&srt, ms(1));
        assert!(notes.is_empty());
        assert_eq!(spans.len(), 2);
    }
}
