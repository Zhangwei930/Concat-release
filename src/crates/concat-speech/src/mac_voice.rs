// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! This Mac's own voices, read through `say`: the system voice on a Mac,
//! as the phone's engine is on Android.
//!
//! The Mac carries voices in many languages, Chinese among them, with
//! nothing to download, and they read offline. Which one reads is the
//! text's: Han characters are read by a voice of China's Mandarin (Tingting
//! where the Mac has her), kana by a Japanese voice, hangul by a Korean
//! one, and anything else by the voice the Mac is set to. Kokoro reads
//! neither Chinese nor Japanese in this build, so on a Mac this is what
//! reads them.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// The command, where every Mac has it.
const SAY: &str = "/usr/bin/say";

/// The rate `say` reads at by default, in words a minute: a speed of 1.
const WORDS_A_MINUTE: f32 = 175.0;

/// Whether this Mac can read aloud.
pub fn available() -> bool {
    Path::new(SAY).exists()
}

/// A language the text is written in, as its letters say, for the voices
/// that read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    /// Han characters with no kana: Chinese.
    Chinese,
    /// Any kana: Japanese.
    Japanese,
    /// Any hangul: Korean.
    Korean,
}

impl Script {
    /// The locales whose voices read it, the most likely first, and the
    /// voice preferred among the first's.
    fn voices(self) -> (&'static [&'static str], &'static str) {
        match self {
            Script::Chinese => (&["zh_CN", "zh_TW", "zh_HK"], "Tingting"),
            Script::Japanese => (&["ja_JP"], "Kyoko"),
            Script::Korean => (&["ko_KR"], "Yuna"),
        }
    }
}

/// The script `text` is written in, when it needs a voice of its own:
/// kana anywhere is Japanese (whose text has Han characters too), hangul
/// Korean, Han Chinese; `None` for text any voice reads.
pub fn script_of(text: &str) -> Option<Script> {
    let (mut han, mut kana, mut hangul) = (false, false, false);
    for c in text.chars() {
        match u32::from(c) {
            0x3040..=0x30FF | 0x31F0..=0x31FF => kana = true,
            0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => hangul = true,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => han = true,
            _ => {}
        }
    }
    if kana {
        Some(Script::Japanese)
    } else if hangul {
        Some(Script::Korean)
    } else if han {
        Some(Script::Chinese)
    } else {
        None
    }
}

/// The voices `say -v ?` lists, as name and locale. A line reads
/// `Tingting (中文（中国大陆）) zh_CN    # 你好！我叫婷婷。`: the name, which
/// may have spaces and brackets in it, then the locale, then its sample.
pub fn parse_voices(listing: &str) -> Vec<(String, String)> {
    listing
        .lines()
        .filter_map(|line| {
            let line = line.split_once('#').map_or(line, |(voice, _)| voice);
            let (name, locale) = line.trim_end().rsplit_once(char::is_whitespace)?;
            let (name, locale) = (name.trim(), locale.trim());
            let shaped = locale.len() >= 5
                && locale.split_once('_').is_some_and(|(language, region)| {
                    !language.is_empty()
                        && language.chars().all(|c| c.is_ascii_lowercase())
                        && !region.is_empty()
                        && region.chars().all(|c| c.is_ascii_alphanumeric())
                });
            (shaped && !name.is_empty()).then(|| (name.to_owned(), locale.to_owned()))
        })
        .collect()
}

/// The voice of `voices` that reads `script`: the preferred one of the
/// first locale that has any, else that locale's first.
pub fn voice_for(voices: &[(String, String)], script: Script) -> Option<&str> {
    let (locales, preferred) = script.voices();
    locales.iter().find_map(|locale| {
        let mut of = voices.iter().filter(|(_, at)| at == locale);
        let first = of.clone().next();
        of.find(|(name, _)| name == preferred || name.starts_with(&format!("{preferred} ")))
            .or(first)
            .map(|(name, _)| name.as_str())
    })
}

/// This Mac's voices, asked for once.
fn voices() -> &'static [(String, String)] {
    static VOICES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    VOICES.get_or_init(|| {
        Command::new(SAY)
            .args(["-v", "?"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|listed| parse_voices(&String::from_utf8_lossy(&listed.stdout)))
            .unwrap_or_default()
    })
}

/// Says `text` into a WAV at `file`, at `speed` (1 is the voice's own
/// pace), in a voice of the text's language. This is the
/// [`crate::tts::SystemVoice`] of a Mac.
pub fn say(text: &str, file: &Path, speed: f32) -> Result<(), String> {
    let mut command = Command::new(SAY);
    if let Some(voice) = script_of(text).and_then(|script| voice_for(voices(), script)) {
        command.args(["-v", voice]);
    }
    if speed.is_finite() && (speed - 1.0).abs() > 0.01 {
        let rate = WORDS_A_MINUTE * speed.clamp(0.25, 4.0);
        command.args(["-r", &format!("{rate:.0}")]);
    }
    // The text goes in on standard input, so a line starting with a dash
    // is read, not taken for an option.
    let mut child = command
        .arg("-o")
        .arg(file)
        .args(["--file-format=WAVE", "--data-format=LEI16@24000", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start the Mac's voice: {error}"))?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| "the Mac's voice took no text".to_owned())
        .and_then(|mut input| {
            input
                .write_all(text.as_bytes())
                .map_err(|error| format!("could not hand the Mac's voice its text: {error}"))
        });
    let finished = child
        .wait_with_output()
        .map_err(|error| format!("the Mac's voice did not finish: {error}"))?;
    written?;
    if !finished.status.success() {
        let said = String::from_utf8_lossy(&finished.stderr);
        return Err(format!("the Mac's voice failed: {}", said.trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_says_which_voice_reads_it() {
        assert_eq!(
            script_of("今天天气很好，我们一起去公园散步吧。"),
            Some(Script::Chinese)
        );
        assert_eq!(script_of("京都 Kyoto 的秋天"), Some(Script::Chinese));
        assert_eq!(
            script_of("今日はとても良い天気ですね。"),
            Some(Script::Japanese)
        );
        assert_eq!(script_of("안녕하세요"), Some(Script::Korean));
        assert_eq!(script_of("Hello there, 2026!"), None);
        assert_eq!(script_of("Bonjour, ça va ?"), None);
    }

    #[test]
    fn the_listing_is_read_for_names_and_locales() {
        let listing = "\
Eddy (中文（中国大陆）)     zh_CN    # 你好！我叫Eddy。
Meijia              zh_TW    # 你好，我叫美佳。
Samantha            en_US    # Hello! My name is Samantha.
Tingting (中文（中国大陆）) zh_CN    # 你好！我叫婷婷。
Kyoko               ja_JP    # こんにちは! 私の名前はKyokoです。
not a voice
";
        let voices = parse_voices(listing);
        assert_eq!(
            voices,
            [
                ("Eddy (中文（中国大陆）)", "zh_CN"),
                ("Meijia", "zh_TW"),
                ("Samantha", "en_US"),
                ("Tingting (中文（中国大陆）)", "zh_CN"),
                ("Kyoko", "ja_JP"),
            ]
            .map(|(name, locale)| (name.to_owned(), locale.to_owned()))
        );
        assert_eq!(
            voice_for(&voices, Script::Chinese),
            Some("Tingting (中文（中国大陆）)")
        );
        assert_eq!(voice_for(&voices, Script::Japanese), Some("Kyoko"));
        assert_eq!(voice_for(&voices, Script::Korean), None);
        // Without Tingting, China's first; without China's, Taiwan's.
        let no_tingting: Vec<_> = voices
            .iter()
            .filter(|(name, _)| !name.starts_with("Tingting"))
            .cloned()
            .collect();
        assert_eq!(
            voice_for(&no_tingting, Script::Chinese),
            Some("Eddy (中文（中国大陆）)")
        );
        let taiwan: Vec<_> = voices
            .iter()
            .filter(|(_, locale)| locale != "zh_CN")
            .cloned()
            .collect();
        assert_eq!(voice_for(&taiwan, Script::Chinese), Some("Meijia"));
    }

    /// The Mac reads Chinese into a WAV the reader takes back.
    #[test]
    fn the_mac_reads_chinese_aloud() {
        if !available() {
            return;
        }
        let file =
            std::env::temp_dir().join(format!("concat-mac-voice-{}.wav", std::process::id()));
        say("今天天气很好。", &file, 1.0).expect("read");
        let info = concat_media::probe(&file).expect("probe");
        // Half a second of 16-bit samples at 24 kHz, and the header.
        let bytes = std::fs::metadata(&file).map_or(0, |meta| meta.len());
        let _ = std::fs::remove_file(&file);
        assert_eq!(info.audio.expect("sound").sample_rate, 24_000);
        assert!(bytes > 24_044, "{bytes} bytes");
    }
}
