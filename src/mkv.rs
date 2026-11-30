use serde::Deserialize;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackKind {
    Video,
    Audio,
    Subtitles,
}

#[derive(Clone, Copy, Debug)]
pub enum FilenameEdge {
    Beginning,
    End,
}

impl TrackKind {
    pub const ALL: [Self; 3] = [Self::Video, Self::Audio, Self::Subtitles];

    pub fn from_identification(value: &str) -> Option<Self> {
        match value {
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            "subtitles" => Some(Self::Subtitles),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Video => "Video tracks",
            Self::Audio => "Audio tracks",
            Self::Subtitles => "Subtitle tracks",
        }
    }

    pub fn singular_name(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Audio => "Audio",
            Self::Subtitles => "Subtitle",
        }
    }

    fn track_option(self) -> &'static str {
        match self {
            Self::Video => "--video-tracks",
            Self::Audio => "--audio-tracks",
            Self::Subtitles => "--subtitle-tracks",
        }
    }

    fn no_track_option(self) -> &'static str {
        match self {
            Self::Video => "--no-video",
            Self::Audio => "--no-audio",
            Self::Subtitles => "--no-subtitles",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u64,
    pub kind: TrackKind,
    pub codec: String,
    pub language: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MediaFile {
    pub path: PathBuf,
    pub output_name: String,
    pub filename_width: Option<f32>,
    pub tracks: Vec<Track>,
    pub chapter_entries: usize,
    pub enabled: bool,
}

impl MediaFile {
    pub fn track(&self, kind: TrackKind, ordinal: usize) -> Option<&Track> {
        self.tracks
            .iter()
            .filter(|track| track.kind == kind)
            .nth(ordinal)
    }

    pub fn track_counts(&self) -> [usize; 4] {
        [
            self.count(TrackKind::Video),
            self.count(TrackKind::Audio),
            self.count(TrackKind::Subtitles),
            self.chapter_entries,
        ]
    }

    fn count(&self, kind: TrackKind) -> usize {
        self.tracks
            .iter()
            .filter(|track| track.kind == kind)
            .count()
    }
}

#[derive(Clone, Debug, Default)]
pub struct TrackSelections {
    video: Vec<bool>,
    audio: Vec<bool>,
    subtitles: Vec<bool>,
}

impl TrackSelections {
    pub fn from_files(files: &[MediaFile], initial_value: bool) -> Self {
        Self {
            video: vec![initial_value; max_track_count(files, TrackKind::Video)],
            audio: vec![initial_value; max_track_count(files, TrackKind::Audio)],
            subtitles: vec![initial_value; max_track_count(files, TrackKind::Subtitles)],
        }
    }

    pub fn len(&self, kind: TrackKind) -> usize {
        self.values(kind).len()
    }

    pub fn get_mut(&mut self, kind: TrackKind, ordinal: usize) -> &mut bool {
        self.values_mut(kind)
            .get_mut(ordinal)
            .expect("ordinal is derived from the selection length")
    }

    pub fn set_all(&mut self, kind: TrackKind, selected: bool) {
        self.values_mut(kind).fill(selected);
    }

    fn selected(&self, kind: TrackKind, ordinal: usize) -> bool {
        self.values(kind).get(ordinal).copied().unwrap_or(false)
    }

    fn values(&self, kind: TrackKind) -> &[bool] {
        match kind {
            TrackKind::Video => &self.video,
            TrackKind::Audio => &self.audio,
            TrackKind::Subtitles => &self.subtitles,
        }
    }

    fn values_mut(&mut self, kind: TrackKind) -> &mut Vec<bool> {
        match kind {
            TrackKind::Video => &mut self.video,
            TrackKind::Audio => &mut self.audio,
            TrackKind::Subtitles => &mut self.subtitles,
        }
    }
}

#[derive(Debug)]
pub enum BatchEvent {
    ProbeStarted(usize),
    ProbeFailed(String),
    FileProbed(Result<MediaFile, (PathBuf, String)>),
    ProbingFinished,
    MuxStarted(usize),
    FileMuxed(usize, Result<PathBuf, String>),
    MuxCancelled,
    MuxFinished,
}

#[derive(Debug, Error)]
pub enum MkvError {
    #[error("mkvmerge could not run: {0}")]
    Launch(String),
    #[error("mkvmerge failed: {0}")]
    Command(String),
    #[error("mkvmerge returned invalid identification JSON: {0}")]
    InvalidIdentification(String),
    #[error("the output filename cannot be empty")]
    EmptyOutputName,
    #[error("the output filename must not contain a folder path")]
    OutputNameContainsPath,
}

#[derive(Debug, Deserialize)]
struct Identification {
    tracks: Vec<IdentifiedTrack>,
    #[serde(default)]
    chapters: Vec<IdentifiedChapters>,
}

#[derive(Debug, Deserialize)]
struct IdentifiedChapters {
    #[serde(default)]
    num_entries: usize,
}

#[derive(Debug, Deserialize)]
struct IdentifiedTrack {
    id: u64,
    #[serde(rename = "type")]
    track_type: String,
    codec: String,
    #[serde(default)]
    properties: IdentifiedProperties,
}

#[derive(Debug, Default, Deserialize)]
struct IdentifiedProperties {
    #[serde(default)]
    language: String,
    #[serde(default)]
    track_name: String,
}

pub fn find_mkvmerge() -> Option<PathBuf> {
    let executable = if cfg!(windows) {
        "mkvmerge.exe"
    } else {
        "mkvmerge"
    };

    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(executable);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    for variable in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(variable) {
            let candidate = PathBuf::from(root).join("MKVToolNix").join(executable);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn validate_mkvmerge(path: &Path) -> Result<(), MkvError> {
    let output = mkvmerge_command(path)
        .arg("-V")
        .output()
        .map_err(|error| MkvError::Launch(error.to_string()))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(MkvError::Command(command_error(&output.stderr)))
    }
}

pub fn find_mkv_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = std::fs::read_dir(folder)?;
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("mkv"))
        })
        .collect();
    paths.sort();
    Ok(paths)
}

pub fn probe_file(mkvmerge_path: &Path, path: &Path) -> Result<MediaFile, (PathBuf, String)> {
    let result = (|| -> Result<MediaFile, MkvError> {
        let output = mkvmerge_command(mkvmerge_path)
            .arg("-J")
            .arg(path)
            .output()
            .map_err(|error| MkvError::Launch(error.to_string()))?;
        if !output.status.success() {
            return Err(MkvError::Command(command_error(&output.stderr)));
        }

        let identification: Identification = serde_json::from_slice(&output.stdout)
            .map_err(|error| MkvError::InvalidIdentification(error.to_string()))?;
        let mut tracks: Vec<_> = identification
            .tracks
            .into_iter()
            .filter_map(|track| {
                TrackKind::from_identification(&track.track_type).map(|kind| Track {
                    id: track.id,
                    kind,
                    codec: track.codec,
                    language: track.properties.language,
                    name: (!track.properties.track_name.is_empty())
                        .then_some(track.properties.track_name),
                })
            })
            .collect();
        tracks.sort_by_key(|track| track.id);

        Ok(MediaFile {
            path: path.to_owned(),
            output_name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            filename_width: None,
            tracks,
            chapter_entries: identification
                .chapters
                .iter()
                .map(|chapters| chapters.num_entries)
                .sum(),
            enabled: true,
        })
    })();

    result.map_err(|error| (path.to_owned(), error.to_string()))
}

pub fn track_slot_summary(files: &[MediaFile], kind: TrackKind, ordinal: usize) -> String {
    let mut summaries = BTreeSet::new();
    for file in files {
        if let Some(track) = file.track(kind, ordinal) {
            let language = if track.language.is_empty() {
                "und".to_owned()
            } else {
                track.language.clone()
            };
            let name = track
                .name
                .as_ref()
                .map(|name| format!(" · {name}"))
                .unwrap_or_default();
            summaries.insert(format!("{language} · {}{name}", track.codec));
        }
    }
    if summaries.is_empty() {
        "Unavailable".to_owned()
    } else {
        summaries.into_iter().collect::<Vec<_>>().join(" / ")
    }
}

pub fn normalized_output_name(name: &str) -> String {
    let name = Path::new(name);
    if name
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mkv"))
    {
        name.to_string_lossy().into_owned()
    } else {
        format!(
            "{}.mkv",
            name.file_stem()
                .unwrap_or(name.as_os_str())
                .to_string_lossy()
        )
    }
}

pub fn remove_filename_character(name: &str, edge: FilenameEdge) -> String {
    let path = Path::new(name.trim());
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    let mut characters: Vec<_> = stem.chars().collect();
    match edge {
        FilenameEdge::Beginning if !characters.is_empty() => {
            characters.remove(0);
        }
        FilenameEdge::End if !characters.is_empty() => {
            characters.pop();
        }
        _ => {}
    }
    format!("{}{extension}", characters.into_iter().collect::<String>())
}

pub fn replace_filename_character(name: &str, from: &str, to: &str) -> String {
    transform_filename_stem(name, |stem| stem.replace(from, to))
}

pub fn insert_into_filename(name: &str, inserted: &str, position: usize) -> String {
    transform_filename_stem(name, |stem| {
        let mut characters: Vec<_> = stem.chars().collect();
        characters.splice(
            position.min(characters.len())..position.min(characters.len()),
            inserted.chars(),
        );
        characters.into_iter().collect()
    })
}

pub fn title_case_filename(name: &str) -> String {
    transform_filename_stem(name, |stem| {
        let mut capitalize = true;
        stem.chars()
            .flat_map(|character| {
                if character.is_alphanumeric() {
                    let transformed: String = if capitalize {
                        character.to_uppercase().collect()
                    } else {
                        character.to_lowercase().collect()
                    };
                    capitalize = false;
                    transformed.chars().collect::<Vec<_>>()
                } else {
                    capitalize = true;
                    vec![character]
                }
            })
            .collect()
    })
}

fn transform_filename_stem(name: &str, transform: impl FnOnce(&str) -> String) -> String {
    let path = Path::new(name.trim());
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default();
    format!("{}{extension}", transform(&stem))
}

pub fn output_path(folder: &Path, name: &str) -> Result<PathBuf, MkvError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(MkvError::EmptyOutputName);
    }
    let path = Path::new(trimmed);
    if path.components().count() != 1 {
        return Err(MkvError::OutputNameContainsPath);
    }
    Ok(folder.join(normalized_output_name(trimmed)))
}

pub fn build_mux_args(
    file: &MediaFile,
    output: &Path,
    selections: &TrackSelections,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("-o"), output.as_os_str().to_owned()];

    for kind in TrackKind::ALL {
        let ids: Vec<_> = file
            .tracks
            .iter()
            .filter(|track| track.kind == kind)
            .enumerate()
            .filter(|(ordinal, _)| selections.selected(kind, *ordinal))
            .map(|(_, track)| track.id.to_string())
            .collect();

        if ids.is_empty() {
            args.push(OsString::from(kind.no_track_option()));
        } else {
            args.push(OsString::from(kind.track_option()));
            args.push(OsString::from(ids.join(",")));
        }
    }

    // Chapters are copied from the source by default; passing --no-chapters disables them.
    args.push(file.path.as_os_str().to_owned());
    args
}

pub fn has_selected_tracks(file: &MediaFile, selections: &TrackSelections) -> bool {
    TrackKind::ALL.into_iter().any(|kind| {
        file.tracks
            .iter()
            .filter(|track| track.kind == kind)
            .enumerate()
            .any(|(ordinal, _)| selections.selected(kind, ordinal))
    })
}

pub fn path_key(path: &Path) -> String {
    let key = path.to_string_lossy();
    if cfg!(windows) {
        key.to_lowercase()
    } else {
        key.into_owned()
    }
}

pub fn command_preview(
    mkvmerge_path: &Path,
    file: &MediaFile,
    output: &Path,
    selections: &TrackSelections,
) -> String {
    let mut parts = vec![quote_argument(&mkvmerge_path.as_os_str().to_string_lossy())];
    parts.extend(
        build_mux_args(file, output, selections)
            .iter()
            .map(|argument| quote_argument(&argument.to_string_lossy())),
    );
    parts.join(" ")
}

pub fn mux_file(
    mkvmerge_path: &Path,
    file: &MediaFile,
    output: &Path,
    selections: &TrackSelections,
) -> Result<PathBuf, String> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }

    let command_output = mkvmerge_command(mkvmerge_path)
        .args(build_mux_args(file, output, selections))
        .output()
        .map_err(|error| error.to_string())?;
    if command_output.status.success() {
        Ok(output.to_owned())
    } else {
        Err(command_error(&command_output.stderr))
    }
}

fn mkvmerge_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

fn max_track_count(files: &[MediaFile], kind: TrackKind) -> usize {
    files
        .iter()
        .map(|file| {
            file.tracks
                .iter()
                .filter(|track| track.kind == kind)
                .count()
        })
        .max()
        .unwrap_or(0)
}

fn command_error(stderr: &[u8]) -> String {
    let message = String::from_utf8_lossy(stderr).trim().to_owned();
    if message.is_empty() {
        "mkvmerge exited without an error message".to_owned()
    } else {
        message
    }
}

fn quote_argument(argument: &str) -> String {
    if argument.chars().any(char::is_whitespace) {
        format!("\"{}\"", argument.replace('"', "\\\""))
    } else {
        argument.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_file() -> MediaFile {
        MediaFile {
            path: PathBuf::from(r"C:\Input\episode.mkv"),
            output_name: "episode.mkv".to_owned(),
            filename_width: None,
            tracks: vec![
                Track {
                    id: 0,
                    kind: TrackKind::Video,
                    codec: "HEVC".to_owned(),
                    language: "eng".to_owned(),
                    name: None,
                },
                Track {
                    id: 1,
                    kind: TrackKind::Audio,
                    codec: "AAC".to_owned(),
                    language: "jpn".to_owned(),
                    name: None,
                },
                Track {
                    id: 3,
                    kind: TrackKind::Audio,
                    codec: "AAC".to_owned(),
                    language: "eng".to_owned(),
                    name: Some("English".to_owned()),
                },
                Track {
                    id: 2,
                    kind: TrackKind::Subtitles,
                    codec: "SubStationAlpha".to_owned(),
                    language: "eng".to_owned(),
                    name: None,
                },
            ],
            chapter_entries: 0,
            enabled: true,
        }
    }

    #[test]
    fn selections_are_ordinal_within_each_track_type() {
        let file = sample_file();
        let mut selections = TrackSelections::from_files(std::slice::from_ref(&file), false);
        selections.set_all(TrackKind::Audio, false);
        *selections.get_mut(TrackKind::Audio, 1) = true;

        let args = build_mux_args(&file, Path::new(r"C:\Output\episode.mkv"), &selections);
        let args: Vec<_> = args
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();

        assert!(args.windows(2).any(|pair| pair == ["--audio-tracks", "3"]));
        assert!(args.contains(&"--no-video".to_owned()));
        assert!(args.contains(&"--no-subtitles".to_owned()));
        assert!(!args.contains(&"2".to_owned()));
    }

    #[test]
    fn missing_selected_ordinal_omits_that_track_type() {
        let mut file = sample_file();
        file.tracks
            .retain(|track| track.kind != TrackKind::Audio || track.id == 1);
        let longer_file = sample_file();
        let mut selections = TrackSelections::from_files(std::slice::from_ref(&longer_file), false);
        *selections.get_mut(TrackKind::Audio, 1) = true;

        let args = build_mux_args(&file, Path::new("out.mkv"), &selections);
        let args: Vec<_> = args
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();

        assert!(args.contains(&"--no-audio".to_owned()));
        assert!(!args.contains(&"--audio-tracks".to_owned()));
    }

    #[test]
    fn output_name_gets_an_mkv_extension() {
        assert_eq!(normalized_output_name("episode"), "episode.mkv");
        assert_eq!(normalized_output_name("episode.mp4"), "episode.mkv");
        assert_eq!(normalized_output_name("episode.MKV"), "episode.MKV");
    }

    #[test]
    fn output_name_rejects_paths() {
        assert!(matches!(
            output_path(Path::new("out"), r"nested\episode"),
            Err(MkvError::OutputNameContainsPath)
        ));
    }

    #[test]
    fn removes_filename_characters_without_changing_extension() {
        assert_eq!(
            remove_filename_character("episode.mkv", FilenameEdge::Beginning),
            "pisode.mkv"
        );
        assert_eq!(
            remove_filename_character("episode.mkv", FilenameEdge::End),
            "episod.mkv"
        );
    }

    #[test]
    fn transforms_filename_stems_without_changing_extensions() {
        assert_eq!(
            replace_filename_character("foo_bar.mkv", "_", " "),
            "foo bar.mkv"
        );
        assert_eq!(
            insert_into_filename("episode.mkv", " S01", 7),
            "episode S01.mkv"
        );
        assert_eq!(
            title_case_filename("the LORD of the.rings.MKV",),
            "The Lord Of The.Rings.MKV"
        );
    }

    #[test]
    fn mux_command_uses_the_edited_output_path() {
        let mut file = sample_file();
        file.output_name = "renamed episode.mkv".to_owned();
        let output = output_path(Path::new(r"C:\Output"), &file.output_name).unwrap();
        let selections = TrackSelections::from_files(std::slice::from_ref(&file), true);

        let args = build_mux_args(&file, &output, &selections);

        assert_eq!(args[0], OsString::from("-o"));
        assert_eq!(args[1], OsString::from(r"C:\Output\renamed episode.mkv"));
    }

    #[test]
    fn reports_when_no_selected_tracks_exist() {
        let file = sample_file();
        let selections = TrackSelections::from_files(std::slice::from_ref(&file), false);

        assert!(!has_selected_tracks(&file, &selections));
    }

    #[test]
    fn does_not_disable_source_chapters() {
        let mut file = sample_file();
        file.chapter_entries = 4;
        let selections = TrackSelections::from_files(std::slice::from_ref(&file), true);

        let args = build_mux_args(&file, Path::new("out.mkv"), &selections);

        assert!(!args.contains(&OsString::from("--no-chapters")));
    }
}
