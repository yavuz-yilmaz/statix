use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

struct Previous {
    original: Option<Vec<u8>>,
    permissions: Option<Permissions>,
    applied: Option<Vec<u8>>,
}

pub(super) struct ExternalFiles(Vec<(&'static str, Option<RegularFile>)>);

struct RegularFile {
    content: Vec<u8>,
    permissions: Permissions,
}

pub(super) struct Journal {
    root: PathBuf,
    lock: PathBuf,
    lock_file: Option<File>,
    changes: BTreeMap<PathBuf, Previous>,
}

impl Journal {
    pub(super) fn acquire(root: &Path) -> Result<Self> {
        let lock = root.join(".slopdetector-fix.lock");
        let lock_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&lock)
            .with_context(|| format!("Cannot acquire repair lock at {}", lock.display()))?;
        Ok(Self {
            root: root.to_owned(),
            lock,
            lock_file: Some(lock_file),
            changes: BTreeMap::new(),
        })
    }

    pub(super) fn apply(
        &mut self,
        relative: &str,
        before: &[u8],
        next: Option<&[u8]>,
    ) -> Result<()> {
        let Some(path) = inside(&self.root, relative)? else {
            bail!("Repair path is outside the project or a symbolic link: {relative}");
        };
        let current = fs::read(&path).with_context(|| format!("Read {relative}"))?;
        ensure!(current == before, "File changed during repair: {relative}");
        let permissions = fs::metadata(&path)?.permissions();
        let applied = next.map(<[u8]>::to_vec);
        if applied.as_ref() == Some(&current) {
            return Ok(());
        }
        write_atomic(&path, applied.as_deref(), Some(&permissions))?;
        self.changes
            .entry(path)
            .and_modify(|previous| {
                previous.applied = applied.clone();
            })
            .or_insert(Previous {
                original: Some(current),
                permissions: Some(permissions),
                applied,
            });
        Ok(())
    }

    pub(super) fn before_external(&self, paths: &[&'static str]) -> Result<ExternalFiles> {
        paths
            .iter()
            .map(|name| {
                let path = self.root.join(name);
                let current = external_file(&path).with_context(|| format!("Snapshot {name}"))?;
                if let Some(previous) = self.changes.get(&path) {
                    ensure!(
                        current.as_ref().map(|entry| &entry.content) == previous.applied.as_ref(),
                        "File changed during repair: {name}"
                    );
                }
                Ok((*name, current))
            })
            .collect::<Result<Vec<_>>>()
            .map(ExternalFiles)
    }

    pub(super) fn after_external(&mut self, snapshot: ExternalFiles) -> Result<()> {
        let mut errors = Vec::new();
        for (name, before) in snapshot.0 {
            let path = self.root.join(name);
            let after = match external_file(&path) {
                Ok(after) => after,
                Err(error) => {
                    errors.push(format!("{name}: {error}"));
                    continue;
                }
            };
            if before.as_ref().map(|entry| &entry.content)
                == after.as_ref().map(|entry| &entry.content)
            {
                continue;
            }
            let applied = after.map(|file| file.content);
            if let Some(previous) = self.changes.get_mut(&path) {
                previous.applied = applied;
            } else {
                let (original, permissions) = match before {
                    Some(file) => (Some(file.content), Some(file.permissions)),
                    None => (None, None),
                };
                self.changes.insert(
                    path,
                    Previous {
                        original,
                        permissions,
                        applied,
                    },
                );
            }
        }
        ensure!(
            errors.is_empty(),
            "Could not record external repair writes: {}",
            errors.join(", ")
        );
        Ok(())
    }

    pub(super) fn rollback(&mut self) -> Result<()> {
        let mut errors = Vec::new();
        self.changes.retain(|path, previous| {
            let current = match read_optional(path) {
                Ok(contents) => contents,
                Err(error) => {
                    errors.push(format!("{}: {error}", path.display()));
                    return true;
                }
            };
            if current != previous.applied {
                errors.push(format!("{} changed after repair", path.display()));
                return true;
            }
            if let Err(error) = write_atomic(
                path,
                previous.original.as_deref(),
                previous.permissions.as_ref(),
            ) {
                errors.push(format!("{}: {error}", path.display()));
                return true;
            }
            false
        });
        ensure!(
            errors.is_empty(),
            "Rollback incomplete: {}",
            errors.join(", ")
        );
        Ok(())
    }

    pub(super) fn count(&self) -> usize {
        self.changes.len()
    }

    pub(super) fn current<'a>(&'a self, relative: &str, fallback: &'a [u8]) -> Option<&'a [u8]> {
        self.changes
            .get(&self.root.join(relative))
            .map_or(Some(fallback), |previous| previous.applied.as_deref())
    }

    pub(super) fn create(&mut self, relative: &str, contents: &[u8]) -> Result<()> {
        let relative = Path::new(relative);
        ensure!(
            relative.components().count() == 1
                && relative
                    .components()
                    .all(|part| matches!(part, Component::Normal(_))),
            "Expected a new file in the project root"
        );
        let path = self.root.join(relative);
        let mut temporary = tempfile::NamedTempFile::new_in(&self.root)?;
        temporary.write_all(contents)?;
        temporary.persist_noclobber(&path)?;
        self.changes.insert(
            path,
            Previous {
                original: None,
                permissions: None,
                applied: Some(contents.to_vec()),
            },
        );
        Ok(())
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        drop(self.lock_file.take());
        let _ = fs::remove_file(&self.lock);
    }
}

fn write_atomic(path: &Path, contents: Option<&[u8]>, mode: Option<&Permissions>) -> Result<()> {
    let Some(contents) = contents else {
        fs::remove_file(path)?;
        return Ok(());
    };
    let parent = path.parent().context("Repair path has no parent")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(contents)?;
    if let Some(mode) = mode {
        temporary.as_file().set_permissions(mode.clone())?;
    }
    temporary.persist(path)?;
    Ok(())
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => fs::read(path).map(Some),
        Ok(_) => Err(io::Error::other(
            "repair target is no longer a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn external_file(path: &Path) -> io::Result<Option<RegularFile>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(RegularFile {
            content: fs::read(path)?,
            permissions: metadata.permissions(),
        })),
        Ok(_) => Err(io::Error::other("repair target is not a regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn inside(root: &Path, relative: &str) -> Result<Option<PathBuf>> {
    let relative = Path::new(relative);
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Ok(None);
    }
    let target = root.join(relative);
    let metadata = match fs::symlink_metadata(&target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.is_file() && target.canonicalize()? == target {
        return Ok(Some(target));
    }
    Ok(None)
}
