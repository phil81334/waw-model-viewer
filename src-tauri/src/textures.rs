//! Read every main IWD in its existing priority, then loose custom colour images.
use crate::iwi;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};

#[derive(Serialize, Deserialize)]
struct Source {
    archive: PathBuf,
    entry: String,
    crc: u32,
    size: u64,
}

#[derive(Serialize, Deserialize)]
struct SavedSources {
    fingerprint: String,
    sources: HashMap<String, Source>,
}

struct OpenArchive {
    length: u64,
    modified: std::time::SystemTime,
    archive: zip::ZipArchive<File>,
}

pub struct Textures {
    sources: HashMap<String, Source>,
    loose_images: HashMap<String, PathBuf>,
    pub fingerprint: String,
    cache: PathBuf,
    pub archives: Vec<String>,
    open_archives: Mutex<HashMap<PathBuf, OpenArchive>>,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn archive_priority(names: &mut [String]) {
    names.sort_by(|a, b| {
        let a_lower = a.to_lowercase();
        let b_lower = b.to_lowercase();
        let a_localised = a_lower.starts_with("localized_");
        let b_localised = b_lower.starts_with("localized_");
        a_localised
            .cmp(&b_localised)
            .then_with(|| b_lower.cmp(&a_lower))
    });
}

// Loose images fill gaps without changing which IWD wins a duplicate.
// Do not follow directory links while walking custom image subfolders.
fn loose_image_files(directory: &Path) -> Result<Vec<(PathBuf, fs::Metadata)>, String> {
    let mut files = Vec::new();
    if !directory.is_dir() {
        return Ok(files);
    }
    let mut pending = vec![directory.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|value| value.eq_ignore_ascii_case("iwi"))
            {
                let metadata = entry.metadata().map_err(|error| error.to_string())?;
                files.push((entry.path(), metadata));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

impl Textures {
    pub fn scan(root: &Path, cache: PathBuf) -> Result<Self, String> {
        let mut archives = Vec::new();
        for entry in
            fs::read_dir(root.join("main")).map_err(|error| format!("Cannot read main: {error}"))?
        {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .is_some_and(|value| value.eq_ignore_ascii_case("iwd"))
            {
                archives.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        archive_priority(&mut archives);
        let image_folder = root.join("raw/images");
        let loose_files = loose_image_files(&image_folder)?;
        if archives.is_empty() && loose_files.is_empty() {
            return Err("No IWD archives or loose raw/images IWI files found.".into());
        }
        // Loose additions, edits and removals must invalidate model eligibility
        // and thumbnails too, not just the decoded image cache.
        let mut loose_images = HashMap::new();
        let mut fingerprint = format!("iwd-and-loose-image-sources-2|{}", root.display());
        for (path, metadata) in loose_files {
            let relative = path
                .strip_prefix(&image_folder)
                .map_err(|error| error.to_string())?;
            let relative = relative.to_string_lossy().replace('\\', "/").to_lowercase();
            let image = relative[..relative.len() - 4].to_owned();
            let modified = metadata
                .modified()
                .map_err(|error| error.to_string())?
                .duration_since(UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_nanos();
            fingerprint.push_str(&format!("|loose:{relative}:{}:{modified}", metadata.len()));
            loose_images.entry(image).or_insert(path);
        }
        for name in &archives {
            let metadata =
                fs::metadata(root.join("main").join(name)).map_err(|error| error.to_string())?;
            let modified = metadata
                .modified()
                .map_err(|error| error.to_string())?
                .duration_since(UNIX_EPOCH)
                .map_err(|error| error.to_string())?
                .as_nanos();
            fingerprint.push_str(&format!("|{name}:{}:{modified}", metadata.len()));
        }
        let fingerprint = digest(fingerprint.as_bytes());
        let index_path = cache.join("sources.json");
        if let Ok(bytes) = fs::read(&index_path) {
            if let Ok(saved) = serde_json::from_slice::<SavedSources>(&bytes) {
                if saved.fingerprint == fingerprint {
                    return Ok(Self {
                        sources: saved.sources,
                        loose_images,
                        fingerprint,
                        cache,
                        archives,
                        open_archives: Mutex::new(HashMap::new()),
                    });
                }
            }
        }
        let mut sources = HashMap::new();
        for name in &archives {
            let path = root.join("main").join(name);
            let file = File::open(&path).map_err(|error| error.to_string())?;
            let mut archive =
                zip::ZipArchive::new(file).map_err(|error| format!("{name}: {error}"))?;
            for index in 0..archive.len() {
                let member = archive.by_index(index).map_err(|error| error.to_string())?;
                let lower = member.name().replace('\\', "/").to_lowercase();
                if member.is_dir() || !lower.starts_with("images/") || !lower.ends_with(".iwi") {
                    continue;
                }
                let image = lower[7..lower.len() - 4].to_owned();
                sources.entry(image).or_insert_with(|| Source {
                    archive: path.clone(),
                    entry: member.name().into(),
                    crc: member.crc32(),
                    size: member.size(),
                });
            }
        }
        let saved = SavedSources {
            fingerprint,
            sources,
        };
        if let Ok(bytes) = serde_json::to_vec(&saved) {
            if fs::create_dir_all(&cache).is_ok() {
                let _ = fs::write(index_path, bytes);
            }
        }
        Ok(Self {
            sources: saved.sources,
            loose_images,
            fingerprint: saved.fingerprint,
            cache,
            archives,
            open_archives: Mutex::new(HashMap::new()),
        })
    }

    pub fn contains(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.sources.contains_key(&name) || self.loose_images.contains_key(&name)
    }

    pub fn archive_for(&self, name: &str) -> Option<String> {
        self.sources.get(&name.to_lowercase()).and_then(|source| {
            source
                .archive
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
        })
    }

    pub fn pixels(&self, name: &str, max_size: u32) -> Result<Vec<u8>, String> {
        if ![512, 2048].contains(&max_size) {
            return Err("Unsupported preview size.".into());
        }
        let image = name.to_lowercase();
        let archive_source = self.sources.get(&image);
        let source_path = match archive_source {
            Some(source) => source.archive.as_path(),
            None => self
                .loose_images
                .get(&image)
                .map(PathBuf::as_path)
                .ok_or_else(|| format!("Missing colour image: {name}"))?,
        };
        let metadata = fs::metadata(source_path).map_err(|error| error.to_string())?;
        let identity = match archive_source {
            Some(source) => format!(
                "{}|{}|{}",
                source.archive.display(),
                source.entry,
                source.crc
            ),
            None => format!("loose|{}", source_path.display()),
        };
        let key = digest(
            format!(
                "{identity}|{}|{:?}|{max_size}",
                metadata.len(),
                metadata.modified()
            )
            .as_bytes(),
        );
        let path = self.cache.join(format!("{key}.rgba"));
        if let Ok(bytes) = fs::read(&path) {
            if bytes.len() >= 8 {
                let width = u32::from_le_bytes(bytes[..4].try_into().unwrap());
                let height = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                if width > 0
                    && height > 0
                    && width <= max_size
                    && height <= max_size
                    && bytes.len() == 8 + width as usize * height as usize * 4
                {
                    return Ok(bytes);
                }
            }
        }
        let source_size = archive_source.map_or(metadata.len(), |source| source.size);
        if source_size > 128 * 1024 * 1024 {
            return Err("Colour image exceeds the supported file size.".into());
        }
        let mut input = Vec::new();
        if let Some(source) = archive_source {
            // Reuse the parsed central directory, not decoded image buffers.
            // Reopen a live archive if its metadata changes while browsing.
            let modified = metadata.modified().map_err(|error| error.to_string())?;
            let mut opened = self
                .open_archives
                .lock()
                .map_err(|error| error.to_string())?;
            let unchanged = opened.get(&source.archive).is_some_and(|archive| {
                archive.length == metadata.len() && archive.modified == modified
            });
            if !unchanged {
                let file = File::open(&source.archive).map_err(|error| error.to_string())?;
                let archive = zip::ZipArchive::new(file).map_err(|error| error.to_string())?;
                opened.insert(
                    source.archive.clone(),
                    OpenArchive {
                        length: metadata.len(),
                        modified,
                        archive,
                    },
                );
            }
            let member = opened
                .get_mut(&source.archive)
                .unwrap()
                .archive
                .by_name(&source.entry)
                .map_err(|error| error.to_string())?;
            member
                .take(128 * 1024 * 1024 + 1)
                .read_to_end(&mut input)
                .map_err(|error| error.to_string())?;
        } else {
            File::open(source_path)
                .map_err(|error| error.to_string())?
                .take(128 * 1024 * 1024 + 1)
                .read_to_end(&mut input)
                .map_err(|error| error.to_string())?;
        }
        if input.len() > 128 * 1024 * 1024 {
            return Err("Colour image exceeds the supported file size.".into());
        }
        let levels = iwi::decode(&input)?;
        let level = levels
            .iter()
            .find(|level| level.width <= max_size && level.height <= max_size)
            .or_else(|| levels.last())
            .ok_or("Colour image has no mip levels.")?;
        if level.faces.len() != 1 {
            return Err("A cubemap cannot be used as a flat colour texture.".into());
        }
        let mut output = Vec::with_capacity(8 + level.faces[0].len());
        output.extend(level.width.to_le_bytes());
        output.extend(level.height.to_le_bytes());
        output.extend(&level.faces[0]);
        fs::create_dir_all(&self.cache).map_err(|error| error.to_string())?;
        fs::write(path, &output).map_err(|error| error.to_string())?;
        Ok(output)
    }
}
