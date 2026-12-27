//! Pure transformations for Vocal Synth note metadata. Piano-roll note operations provide explicit lineage so
//! lyrics and expression follow notes without changing their musical timing.

use crate::song::{Clip, Event, VocalNoteState, VocalPitchPoint};

use super::notes::{CopyLineage, JoinLineage, NoteSpan, SliceLineage, note};

/// Re-anchors selected states after a one-to-one selected-note transformation (move, transpose, quantize, etc.).
pub(super) fn follow_selected(
    clip: &mut Clip,
    before: &[Event],
    before_selected: &[bool],
    after: &[Event],
    after_selected: &[bool],
) {
    let anchors = |events: &[Event], selected: &[bool]| -> Vec<(u32, u8)> {
        events
            .iter()
            .zip(selected)
            .filter(|(_, on)| **on)
            .filter_map(|(event, _)| note(event).map(|(pos, _, key)| (pos as u32, key)))
            .collect()
    };
    let mut from = anchors(before, before_selected);
    let mut to = anchors(after, after_selected);
    from.sort_unstable();
    to.sort_unstable();
    if from.len() != to.len() {
        return;
    }
    for state in &mut clip.file.vocal_notes {
        if let Some(index) = from
            .iter()
            .position(|anchor| *anchor == (state.pos, state.key))
        {
            (state.pos, state.key) = to[index];
        }
    }
}

/// Copies every source state named by explicit lineage to its generated note, leaving the source intact.
pub(super) fn copy_lineage(clip: &mut Clip, lineage: &[CopyLineage]) {
    let additions: Vec<_> = lineage
        .iter()
        .filter_map(|pair| {
            let mut state = clip
                .file
                .vocal_notes
                .iter()
                .find(|state| (state.pos, state.key) == (pair.source.start, pair.source.key))?
                .clone();
            (state.pos, state.key) = (pair.copy.start, pair.copy.key);
            Some(state)
        })
        .collect();
    clip.file.vocal_notes.extend(additions);
}

/// Captures vocal states belonging to selected note events for the shared Piano Roll clipboard.
pub(super) fn selected_states(clip: &Clip, selected: &[bool]) -> Vec<VocalNoteState> {
    let anchors: Vec<_> = clip
        .events
        .iter()
        .zip(selected)
        .filter(|(_, on)| **on)
        .filter_map(|(event, _)| note(event).map(|(pos, _, key)| (pos as u32, key)))
        .collect();
    clip.file
        .vocal_notes
        .iter()
        .filter(|state| anchors.contains(&(state.pos, state.key)))
        .cloned()
        .collect()
}

/// Applies a copied clipboard's uniform timeline/key offset. States without a corresponding note are ignored.
pub(super) fn copy_offset(
    clip: &mut Clip,
    states: &[VocalNoteState],
    tick_offset: i64,
    key_offset: i16,
) {
    let additions: Vec<_> = states
        .iter()
        .filter_map(|source| {
            let pos = i64::from(source.pos).checked_add(tick_offset)?;
            let key = i16::from(source.key).checked_add(key_offset)?;
            if pos < 0 || pos > i64::from(u32::MAX) || !(0..=127).contains(&key) {
                return None;
            }
            let mut copy = source.clone();
            (copy.pos, copy.key) = (pos as u32, key as u8);
            Some(copy)
        })
        .collect();
    clip.file.vocal_notes.extend(additions);
}

/// Slices attached metadata according to the source-to-piece map. Only the first piece keeps the lyric and expression;
/// later pieces carry an explicit blank-lyric continuation marker.
pub(super) fn slice_lineage(clip: &mut Clip, lineage: &[SliceLineage]) {
    let mut output = Vec::new();
    for split in lineage {
        let Some(mut first) = clip
            .file
            .vocal_notes
            .iter()
            .find(|state| (state.pos, state.key) == (split.source.start, split.source.key))
            .cloned()
        else {
            continue;
        };
        let Some(head) = split.pieces.first() else {
            continue;
        };
        first.pos = head.start;
        first.key = head.key;
        let fraction = (head.len / split.source.len).clamp(0.0, 1.0);
        first.pitch = crop_pitch(&first.pitch, fraction);
        output.push(first.clone());
        for piece in split.pieces.iter().skip(1) {
            output.push(VocalNoteState {
                pos: piece.start,
                key: piece.key,
                lyric: String::new(),
                continuation: true,
                dynamics: 0.5,
                breathiness: 0.0,
                formant: 0.5,
                pitch: Vec::new(),
            });
        }
    }
    let consumed: Vec<_> = lineage
        .iter()
        .map(|split| (split.source.start, split.source.key))
        .collect();
    clip.file
        .vocal_notes
        .retain(|state| !consumed.contains(&(state.pos, state.key)));
    clip.file.vocal_notes.extend(output);
}

/// Joins the source metadata into one note. The first lyric and scalar expression win; pitch points are merged by
/// converting each source curve from note-relative time to the joined note's timeline.
pub(super) fn join_lineage(clip: &mut Clip, lineage: &JoinLineage) {
    let existing: Vec<_> = lineage
        .sources
        .iter()
        .filter_map(|source| {
            clip.file
                .vocal_notes
                .iter()
                .find(|state| (state.pos, state.key) == (source.start, source.key))
                .cloned()
                .map(|state| (*source, state))
        })
        .collect();
    if existing.is_empty() {
        return;
    }
    let first_source = lineage.sources[0];
    let first = existing
        .iter()
        .find(|(source, _)| *source == first_source)
        .map(|(_, state)| state.clone());
    let mut joined = first.unwrap_or_else(|| VocalNoteState {
        pos: lineage.joined.start,
        key: lineage.joined.key,
        lyric: String::new(),
        continuation: false,
        dynamics: 0.5,
        breathiness: 0.0,
        formant: 0.5,
        pitch: Vec::new(),
    });
    joined.pos = lineage.joined.start;
    joined.key = lineage.joined.key;
    joined.pitch = merge_pitch(&lineage.sources, &existing, lineage.joined.len);
    let consumed: Vec<_> = lineage
        .sources
        .iter()
        .map(|source| (source.start, source.key))
        .collect();
    clip.file
        .vocal_notes
        .retain(|state| !consumed.contains(&(state.pos, state.key)));
    clip.file.vocal_notes.push(joined);
}

/// Removes stale states left by a note deletion. Unrelated notes and clips are untouched.
pub(super) fn prune(clip: &mut Clip) {
    let events = &clip.events;
    clip.file.vocal_notes.retain(|state| {
        events.iter().any(|event| {
            note(event).is_some_and(|(pos, _, key)| pos as u32 == state.pos && key == state.key)
        })
    });
}

fn crop_pitch(points: &[VocalPitchPoint], fraction: f64) -> Vec<VocalPitchPoint> {
    if points.is_empty() {
        return Vec::new();
    }
    let fraction = fraction as f32;
    if fraction <= 0.0 {
        return Vec::new();
    }
    let mut output: Vec<_> = points
        .iter()
        .copied()
        .filter(|point| point.offset < fraction)
        .map(|point| VocalPitchPoint {
            offset: (point.offset / fraction).clamp(0.0, 1.0),
            cents: point.cents,
        })
        .collect();
    let end = curve_at(points, fraction);
    if output.last().is_none_or(|point| point.offset < 1.0) {
        output.push(VocalPitchPoint {
            offset: 1.0,
            cents: end,
        });
    }
    output.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    output
}

fn merge_pitch(
    sources: &[NoteSpan],
    states: &[(NoteSpan, VocalNoteState)],
    joined_len: f64,
) -> Vec<VocalPitchPoint> {
    let mut output = Vec::new();
    for source in sources {
        let Some((_, state)) = states.iter().find(|(span, _)| span == source) else {
            continue;
        };
        let offset = (f64::from(source.start) - f64::from(sources[0].start)) / joined_len;
        let scale = source.len / joined_len;
        let first = curve_at(&state.pitch, 0.0);
        let last = curve_at(&state.pitch, 1.0);
        output.push(VocalPitchPoint {
            offset: offset as f32,
            cents: first,
        });
        for point in &state.pitch {
            if point.offset > 0.0 && point.offset < 1.0 {
                output.push(VocalPitchPoint {
                    offset: (offset + f64::from(point.offset) * scale) as f32,
                    cents: point.cents,
                });
            }
        }
        output.push(VocalPitchPoint {
            offset: (offset + scale) as f32,
            cents: last,
        });
    }
    output.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    output.dedup_by(|a, b| {
        if a.offset == b.offset {
            // Keep the later segment's boundary value at a join point.
            a.cents = b.cents;
            true
        } else {
            false
        }
    });
    output
}

fn curve_at(points: &[VocalPitchPoint], at: f32) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    let after = points.partition_point(|point| point.offset < at);
    let left = after.checked_sub(1).and_then(|index| points.get(index));
    let right = points.get(after);
    match (left, right) {
        (Some(a), Some(b)) if b.offset > a.offset => {
            let t = ((at - a.offset) / (b.offset - a.offset)).clamp(0.0, 1.0);
            a.cents + (b.cents - a.cents) * t * t * (3.0 - 2.0 * t)
        }
        (Some(point), _) | (_, Some(point)) => point.cents,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::song::{ChannelKind, Song, VocalPitchPoint};
    use crate::ui::piano_roll::notes::{NoteSpan, SliceLineage};

    fn state(pos: u32, key: u8, lyric: &str) -> VocalNoteState {
        VocalNoteState {
            pos,
            key,
            lyric: lyric.into(),
            continuation: false,
            dynamics: 0.7,
            breathiness: 0.2,
            formant: 0.6,
            pitch: vec![
                VocalPitchPoint { offset: 0.0, cents: 0.0 },
                VocalPitchPoint { offset: 0.5, cents: 100.0 },
                VocalPitchPoint { offset: 1.0, cents: 0.0 },
            ],
        }
    }

    fn clip() -> Clip {
        let mut song = Song::default();
        song.add_channel(ChannelKind::Synth(crate::song::SynthKind::VocalSynth));
        song.channels[1].lanes[0].add_clip(0, 4.0).clone()
    }

    fn note_event(pos: u32, len: f64, key: u8) -> Event {
        Event::Note {
            pos,
            len_beats: len / f64::from(crate::song::PPQ),
            key,
            velocity: Event::DEFAULT_VELOCITY,
            pan: Event::DEFAULT_PAN,
            slide: false,
        }
    }

    #[test]
    fn copied_vocal_state_keeps_source_and_moves_its_anchor() {
        let mut clip = clip();
        clip.file.vocal_notes.push(state(0, 60, "la"));
        let lineage = [CopyLineage {
            source: NoteSpan { start: 0, len: 64.0, key: 60 },
            copy: NoteSpan { start: 64, len: 64.0, key: 72 },
        }];
        copy_lineage(&mut clip, &lineage);
        assert_eq!(clip.file.vocal_notes.len(), 2);
        assert_eq!((clip.file.vocal_notes[0].pos, clip.file.vocal_notes[0].key), (0, 60));
        assert_eq!((clip.file.vocal_notes[1].pos, clip.file.vocal_notes[1].key), (64, 72));
        assert_eq!(clip.file.vocal_notes[1].lyric, "la");
        assert_eq!(clip.file.vocal_notes[1].pitch, clip.file.vocal_notes[0].pitch);
    }

    #[test]
    fn moving_selected_notes_reanchors_state_without_changing_relative_curve_and_delete_prunes_only_orphans() {
        let mut clip = clip();
        clip.events = vec![note_event(0, 64.0, 60), note_event(128, 64.0, 62)];
        clip.file.vocal_notes = vec![state(0, 60, "la"), state(128, 62, "mi")];
        let before = clip.events.clone();
        let after = vec![note_event(64, 64.0, 61), note_event(128, 64.0, 62)];
        let curve = clip.file.vocal_notes[0].pitch.clone();
        follow_selected(&mut clip, &before, &[true, false], &after, &[true, false]);
        assert_eq!((clip.file.vocal_notes[0].pos, clip.file.vocal_notes[0].key), (64, 61));
        assert_eq!(clip.file.vocal_notes[0].pitch, curve);
        clip.events.remove(0);
        prune(&mut clip);
        assert_eq!(clip.file.vocal_notes.len(), 1);
        assert_eq!(clip.file.vocal_notes[0].lyric, "mi");
    }

    #[test]
    fn slice_keeps_the_lyric_and_cropped_curve_on_the_head_and_marks_later_pieces_as_continuations() {
        let mut clip = clip();
        clip.file.vocal_notes.push(state(0, 60, "か"));
        let lineage = [SliceLineage {
            source: NoteSpan { start: 0, len: 128.0, key: 60 },
            pieces: vec![
                NoteSpan { start: 0, len: 64.0, key: 60 },
                NoteSpan { start: 64, len: 64.0, key: 60 },
            ],
        }];
        slice_lineage(&mut clip, &lineage);
        assert_eq!(clip.file.vocal_notes.len(), 2);
        let first = &clip.file.vocal_notes[0];
        assert_eq!(first.lyric, "か");
        assert!(!first.continuation);
        assert_eq!(first.pitch.last().unwrap().offset, 1.0);
        assert!((first.pitch.last().unwrap().cents - 100.0).abs() < 1e-5);
        let next = &clip.file.vocal_notes[1];
        assert!(next.lyric.is_empty() && next.continuation);
        assert!(next.pitch.is_empty());
        assert_eq!((next.dynamics, next.breathiness, next.formant), (0.5, 0.0, 0.5));
    }

    #[test]
    fn join_keeps_first_scalars_and_maps_each_pitch_curve_into_the_joined_timeline() {
        let mut clip = clip();
        clip.file.vocal_notes = vec![state(0, 60, "a"), state(64, 60, "ignored")];
        clip.file.vocal_notes[1].pitch[1].cents = 250.0;
        clip.file.vocal_notes[1].dynamics = 0.1;
        let lineage = JoinLineage {
            sources: vec![
                NoteSpan { start: 0, len: 64.0, key: 60 },
                NoteSpan { start: 64, len: 64.0, key: 60 },
            ],
            joined: NoteSpan { start: 0, len: 128.0, key: 60 },
        };
        join_lineage(&mut clip, &lineage);
        assert_eq!(clip.file.vocal_notes.len(), 1);
        let state = &clip.file.vocal_notes[0];
        assert_eq!(state.lyric, "a");
        assert_eq!(state.dynamics, 0.7);
        assert_eq!(state.breathiness, 0.2);
        assert_eq!(state.formant, 0.6);
        assert!(state.pitch.iter().any(|point| point.offset == 0.75 && point.cents == 250.0));
    }
}
