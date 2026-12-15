pub mod bass_strings;
pub mod brass_reed_pipe;
pub mod drums;
pub mod jazz;
pub mod orchestra;
pub mod organ_guitar;
pub mod piano_chromatic;
pub mod synth_ethnic_sfx;
pub mod wagakki;

use crate::synth::drum::DrumPatch;
use crate::synth::patch::PresetMetadata;

use bass_strings::PRESETS_32_55;
use brass_reed_pipe::PRESETS_56_79;
use drums::GM_DRUMS;
use jazz::JAZZ_PRESETS;
pub use jazz::{JAZZ_BANK, JAZZ_COUNT};
use orchestra::ORCHESTRA_PRESETS;
pub use orchestra::{ORCHESTRA_BANK, ORCHESTRA_COUNT};
use organ_guitar::PRESETS_16_31;
use piano_chromatic::PRESETS_0_15;
use synth_ethnic_sfx::PRESETS_80_127;
use wagakki::WAGAKKI_PRESETS;
pub use wagakki::{WAGAKKI_BANK, WAGAKKI_COUNT};

const fn build_all_presets() -> [PresetMetadata; 128] {
    // Placeholder element replaced cleanly via loop in const context
    let mut table: [PresetMetadata; 128] = [PRESETS_0_15[0]; 128];
    let mut i = 0;
    while i < 16 {
        table[i] = PRESETS_0_15[i];
        i += 1;
    }
    let mut i = 0;
    while i < 16 {
        table[16 + i] = PRESETS_16_31[i];
        i += 1;
    }
    let mut i = 0;
    while i < 24 {
        table[32 + i] = PRESETS_32_55[i];
        i += 1;
    }
    let mut i = 0;
    while i < 24 {
        table[56 + i] = PRESETS_56_79[i];
        i += 1;
    }
    let mut i = 0;
    while i < 48 {
        table[80 + i] = PRESETS_80_127[i];
        i += 1;
    }
    table
}

/// Complete array of all 128 General MIDI melodic presets (programs 0..=127).
pub static ALL_PRESETS: [PresetMetadata; 128] = build_all_presets();

/// Returns all 128 General MIDI melodic presets.
pub fn all_presets() -> &'static [PresetMetadata; 128] {
    &ALL_PRESETS
}

/// Looks up a preset by General MIDI program number (`0..=127`).
pub fn get_preset(program: u8) -> &'static PresetMetadata {
    &ALL_PRESETS[(program & 0x7F) as usize]
}

/// Returns the 和楽器 (Japanese traditional instrument) bank — Bank Select MSB 1.
pub fn wagakki_presets() -> &'static [PresetMetadata; WAGAKKI_COUNT] {
    &WAGAKKI_PRESETS
}

/// Returns the オーケストラ (Orchestra) bank — Bank Select MSB 2.
pub fn orchestra_presets() -> &'static [PresetMetadata; ORCHESTRA_COUNT] {
    &ORCHESTRA_PRESETS
}

/// Returns the ジャズ (Jazz) bank — Bank Select MSB 3.
pub fn jazz_presets() -> &'static [PresetMetadata; JAZZ_COUNT] {
    &JAZZ_PRESETS
}

/// Returns the presets of bank `bank` (0 = General MIDI, 1 = 和楽器, 2 = オーケストラ, 3 = ジャズ; empty otherwise).
pub fn bank_presets(bank: u8) -> &'static [PresetMetadata] {
    match bank {
        0 => &ALL_PRESETS,
        WAGAKKI_BANK => &WAGAKKI_PRESETS,
        ORCHESTRA_BANK => &ORCHESTRA_PRESETS,
        JAZZ_BANK => &JAZZ_PRESETS,
        _ => &[],
    }
}

/// Every preset of every bank: GM (Bank 0), 和楽器 (Bank 1), オーケストラ (Bank 2), and ジャズ (Bank 3).
pub fn all_bank_presets() -> impl Iterator<Item = &'static PresetMetadata> {
    ALL_PRESETS
        .iter()
        .chain(WAGAKKI_PRESETS.iter())
        .chain(ORCHESTRA_PRESETS.iter())
        .chain(JAZZ_PRESETS.iter())
}

/// Bank-aware lookup (Bank Select MSB + Program Change). Programs that do not exist in the
/// selected bank fall back to the General MIDI program, like GS/XG sound modules do.
pub fn get_bank_preset(bank: u8, program: u8) -> &'static PresetMetadata {
    bank_presets(bank)
        .get((program & 0x7F) as usize)
        .unwrap_or_else(|| get_preset(program))
}

/// Searches for a single preset matching either a GM program number (0..127), English name,
/// or Japanese name across all banks (exact match preferred, General MIDI first, otherwise
/// first substring match).
pub fn find_preset(query: &str) -> Option<&'static PresetMetadata> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    if let Ok(num) = q.parse::<u8>() {
        if num <= 127 {
            return Some(get_preset(num));
        }
    }
    let q_lower = q.to_lowercase();
    if let Some(exact) =
        all_bank_presets().find(|p| p.name_en.to_lowercase() == q_lower || p.name_ja == q)
    {
        return Some(exact);
    }
    all_bank_presets()
        .find(|p| p.name_en.to_lowercase().contains(&q_lower) || p.name_ja.contains(q))
}

/// Returns all presets (all banks) whose English/Japanese name or family matches `query`.
/// `"wagakki"` / `"和楽器"`, `"orchestra"` / `"オーケストラ"`, and `"jazz"` / `"ジャズ"`
/// also match their respective banks.
pub fn search_presets(query: &str) -> Vec<&'static PresetMetadata> {
    let q = query.trim();
    let q_lower = q.to_lowercase();
    let bank_match = |p: &PresetMetadata| {
        (p.bank == WAGAKKI_BANK && (q_lower.contains("wagakki") || q.contains("和楽器")))
            || (p.bank == ORCHESTRA_BANK
                && (q_lower.contains("orchestra") || q.contains("オーケストラ")))
            || (p.bank == JAZZ_BANK && (q_lower.contains("jazz") || q.contains("ジャズ")))
    };
    all_bank_presets()
        .filter(|p| {
            bank_match(p)
                || p.name_en.to_lowercase().contains(&q_lower)
                || p.name_ja.contains(q)
                || p.family.name_en().to_lowercase().contains(&q_lower)
                || p.family.name_ja().contains(q)
        })
        .collect()
}

/// Returns all 47 General MIDI Standard Drum Kit definitions (MIDI notes 35..=81).
pub fn all_drums() -> &'static [DrumPatch; 47] {
    &GM_DRUMS
}

/// Looks up a GM drum instrument by MIDI note (`35..=81`).
/// Notes outside `35..=81` wrap gracefully to a valid drum patch so percussion never drops silently.
pub fn get_drum_patch(note: u8) -> &'static DrumPatch {
    if (35..=81).contains(&note) {
        &GM_DRUMS[(note - 35) as usize]
    } else {
        // Fallback mapping for non-standard drum notes
        let idx = (note as usize) % GM_DRUMS.len();
        &GM_DRUMS[idx]
    }
}

/// Looks up exact drum metadata if `note` is within `35..=81`.
pub fn get_drum_info(note: u8) -> Option<&'static DrumPatch> {
    if (35..=81).contains(&note) {
        Some(&GM_DRUMS[(note - 35) as usize])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bank_lookup_and_names() {
        assert_eq!(get_bank_preset(0, 107).name_en, "Koto");
        assert_eq!(get_bank_preset(WAGAKKI_BANK, 0).name_ja, "琵琶");
        assert_eq!(get_bank_preset(ORCHESTRA_BANK, 0).name_en, "Alto Flute");
        assert_eq!(get_bank_preset(JAZZ_BANK, 11).name_en, "Flugelhorn");
        // Unknown program in a bank and unknown banks fall back to General MIDI
        assert_eq!(get_bank_preset(WAGAKKI_BANK, 120).program, 120);
        assert_eq!(get_bank_preset(ORCHESTRA_BANK, 120).program, 120);
        assert_eq!(get_bank_preset(JAZZ_BANK, 120).program, 120);
        assert_eq!(get_bank_preset(9, 3).bank, 0);
        // GM names win exact matches; extension bank names are found by Japanese and English name
        assert_eq!(find_preset("koto").unwrap().bank, 0);
        assert_eq!(find_preset("篳篥").unwrap().bank, WAGAKKI_BANK);
        assert_eq!(find_preset("shinobue").unwrap().name_ja, "篠笛");
        assert_eq!(find_preset("flugelhorn").unwrap().bank, JAZZ_BANK);
        assert_eq!(find_preset("フリューゲルホルン").unwrap().bank, JAZZ_BANK);
        assert_eq!(find_preset("bass clarinet").unwrap().bank, ORCHESTRA_BANK);
        assert_eq!(
            find_preset("コントラファゴット").unwrap().bank,
            ORCHESTRA_BANK
        );
        assert_eq!(search_presets("和楽器").len(), WAGAKKI_COUNT);
        assert!(search_presets("オーケストラ").len() >= ORCHESTRA_COUNT);
        assert!(search_presets("ジャズ").len() >= JAZZ_COUNT);
    }

    #[test]
    fn physical_modeling_presets_have_no_default_chorus() {
        let mut checked = 0;
        for p in all_bank_presets() {
            if p.patch.is_physical_modeling() {
                checked += 1;
                assert_eq!(
                    p.default_chorus, 0.0,
                    "physical-modeling preset bank {} program {} ({} {}) must have default_chorus == 0",
                    p.bank, p.program, p.name_en, p.name_ja
                );
            }
        }
        assert!(checked > 0);
    }

    #[test]
    fn synth_organ_and_electric_presets_keep_default_chorus() {
        // Chorus remains part of the intended character for synth/organ/electric presets.
        // Electric Piano 1 is ModalPercussion since #13, so it follows the
        // physical-modeling no-default-chorus rule above.
        assert!(get_preset(5).default_chorus > 0.0); // Electric Piano 2 (Fm4Op)
        assert!(get_preset(16).default_chorus > 0.0); // Drawbar Organ (AdditiveOrgan)
        assert!(get_preset(89).default_chorus > 0.0); // Pad 2 (Warm) (FormantSubtractive)
        assert!(get_bank_preset(JAZZ_BANK, 1).default_chorus > 0.0); // Wurlitzer 200A
        assert!(get_bank_preset(JAZZ_BANK, 3).default_chorus > 0.0); // Jazz Organ
    }

    #[test]
    fn preset_table_indices_are_contiguous() {
        for (i, p) in ALL_PRESETS.iter().enumerate() {
            assert_eq!(p.program as usize, i);
            assert!(!p.name_en.is_empty());
            assert!(!p.name_ja.is_empty());
        }
        for (i, p) in WAGAKKI_PRESETS.iter().enumerate() {
            assert_eq!(p.program as usize, i);
            assert_eq!(p.bank, WAGAKKI_BANK);
            assert!(!p.name_en.is_empty() && !p.name_ja.is_empty());
        }
        for (i, p) in ORCHESTRA_PRESETS.iter().enumerate() {
            assert_eq!(p.program as usize, i);
            assert_eq!(p.bank, ORCHESTRA_BANK);
            assert!(!p.name_en.is_empty() && !p.name_ja.is_empty());
        }
        for (i, p) in JAZZ_PRESETS.iter().enumerate() {
            assert_eq!(p.program as usize, i);
            assert_eq!(p.bank, JAZZ_BANK);
            assert!(!p.name_en.is_empty() && !p.name_ja.is_empty());
        }
        for p in ALL_PRESETS.iter() {
            assert_eq!(p.bank, 0);
        }
        for (i, d) in GM_DRUMS.iter().enumerate() {
            assert_eq!(d.note as usize, 35 + i);
            assert!(!d.name_en.is_empty());
            assert!(!d.name_ja.is_empty());
        }
    }

    #[test]
    fn modal_presets_are_expanded_and_metal_tables_beat() {
        use crate::dsp::modal::{ModeSpec, MAX_MODES};
        use crate::synth::drum::DrumModelKind;
        use crate::synth::patch::SynthEngineKind;

        fn modes_of(p: &PresetMetadata) -> &'static [ModeSpec] {
            match p.patch {
                SynthEngineKind::ModalPercussion(m) => m.modes,
                _ => panic!("{} is not a modal preset", p.name_en),
            }
        }
        fn has_beating_pair(modes: &[ModeSpec]) -> bool {
            modes.iter().enumerate().any(|(i, a)| {
                modes[i + 1..]
                    .iter()
                    .any(|b| (a.ratio - b.ratio).abs() / a.ratio.max(1e-6) < 0.005)
            })
        }

        // Key instruments named in the issue: rich tables now that MAX_MODES = 32.
        let key_presets: [(&str, &PresetMetadata, usize); 4] = [
            ("Tubular Bells", get_preset(14), 16),
            ("Timpani", get_preset(47), 14),
            ("Taiko Drum", get_preset(116), 14),
            ("Mokugyo", get_bank_preset(WAGAKKI_BANK, 20), 14),
        ];
        for (label, preset, min_modes) in key_presets {
            let modes = modes_of(preset);
            assert!(
                modes.len() >= min_modes,
                "{label} has only {} modes (expected >= {min_modes})",
                modes.len()
            );
            assert!(
                modes.len() <= MAX_MODES,
                "{label} has {} modes, exceeds MAX_MODES={MAX_MODES}",
                modes.len()
            );
        }
        assert!(
            has_beating_pair(modes_of(get_preset(14))),
            "tubular bells must beat"
        );

        // Bell/cymbal/gong-like modal presets carry at least one detuned doublet.
        let beating_presets = [
            ("Tubular Bells", get_preset(14)),
            ("Tinkle Bell", get_preset(112)),
            ("Agogo", get_preset(113)),
            ("Steel Drums", get_preset(114)),
            ("Orchestral Tam-Tam", get_bank_preset(ORCHESTRA_BANK, 24)),
            ("Crotales", get_bank_preset(ORCHESTRA_BANK, 25)),
            ("Orchestral Chimes", get_bank_preset(ORCHESTRA_BANK, 26)),
            ("Orchestral Triangle", get_bank_preset(ORCHESTRA_BANK, 27)),
            ("Atarigane", get_bank_preset(WAGAKKI_BANK, 18)),
            ("Rin", get_bank_preset(WAGAKKI_BANK, 21)),
            ("Suzu", get_bank_preset(WAGAKKI_BANK, 22)),
        ];
        for (label, preset) in beating_presets {
            let modes = modes_of(preset);
            assert!(
                has_beating_pair(modes),
                "{label} ({}) should contain a close detuned pair",
                preset.name_en
            );
        }

        // Every modal preset fits in the bank (no silent truncation).
        for preset in all_bank_presets() {
            if let SynthEngineKind::ModalPercussion(_) = preset.patch {
                let modes = modes_of(preset);
                assert!(!modes.is_empty());
                assert!(
                    modes.len() <= MAX_MODES,
                    "GM/bank #{} {} has {} modes > MAX_MODES",
                    preset.program,
                    preset.name_en,
                    modes.len()
                );
            }
        }

        // GM drum modal tables: metal ones expanded with inharmonic partials + beating pair,
        // membrane ones expanded with Bessel-style ratios; all fit within MAX_MODES.
        const METAL_DRUM_NOTES: [u8; 6] = [53, 56, 67, 68, 80, 81]; // ride bell, cowbell, agogo, triangles
        const MEMBRANE_DRUM_NOTES: [u8; 5] = [60, 61, 63, 64, 65]; // bongos, congas, timbale
        for drum in GM_DRUMS.iter() {
            let DrumModelKind::ModalDrum { modes, .. } = drum.model else {
                continue;
            };
            assert!(
                modes.len() <= MAX_MODES,
                "drum {} ({}) has {} modes > MAX_MODES",
                drum.note,
                drum.name_en,
                modes.len()
            );
            if METAL_DRUM_NOTES.contains(&drum.note) {
                assert!(
                    modes.len() >= 10,
                    "metal drum {} ({}) has only {} modes",
                    drum.note,
                    drum.name_en,
                    modes.len()
                );
                assert!(
                    has_beating_pair(modes),
                    "metal drum {} ({}) should contain a beating pair",
                    drum.note,
                    drum.name_en
                );
            }
            if MEMBRANE_DRUM_NOTES.contains(&drum.note) {
                assert!(
                    modes.len() >= 8,
                    "membrane drum {} ({}) has only {} modes",
                    drum.note,
                    drum.name_en,
                    modes.len()
                );
            }
        }
    }
}
