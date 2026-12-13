//! Local, permission-scoped hints for the host catalog. No tree walk, timer or model call.
use std::collections::VecDeque;
use std::sync::Mutex;

use codex_exec_server::EnvironmentAccess;
use codex_exec_server::EnvironmentAccessExt;
use codex_exec_server::EnvironmentAccessKey;
use codex_exec_server::FileMetadata;
use codex_exec_server::GetMetadataOptions;
use codex_exec_server::ReadFileOptions;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;

use crate::plugin_index::Project;

const MAX_MANIFEST_BYTES: u64 = 128 * 1024;
const MARKERS: &[(&str, &str)] = &[
    ("package.json", ""),
    ("eas.json", "expo"),
    ("wrangler.toml", "cloudflare"),
    ("wrangler.json", "cloudflare"),
    ("wrangler.jsonc", "cloudflare"),
    ("convex.json", "convex"),
];

struct Entry {
    path: PathUri,
    access: EnvironmentAccessKey,
    metadata: FileMetadata,
    project: Project,
}

#[derive(Default)]
pub(crate) struct ManifestCache(Mutex<VecDeque<Entry>>);

impl ManifestCache {
    pub(crate) fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(crate) async fn discover(
        &self,
        fs: &dyn EnvironmentAccess,
        root: &AbsolutePathBuf,
        cwd: &AbsolutePathBuf,
    ) -> Project {
        let mut paths = Vec::new();
        for dir in cwd.ancestors().take(6) {
            paths.extend(
                MARKERS
                    .iter()
                    .map(|(file, _)| PathUri::from_abs_path(&dir.join(file))),
            );
            if dir == *root {
                break;
            }
        }
        let mut project = Project::default();
        let options = GetMetadataOptions {
            follow_symlinks: false,
        };
        let Ok(results) = fs.get_metadata_batch(&paths, options).await else {
            return project;
        };
        // Stop at the nearest package, even if its manifest is unreadable. Do not
        // attribute a sibling app's dependencies to the current workspace.
        for (dirs, files) in paths
            .chunks(MARKERS.len())
            .zip(results.chunks(MARKERS.len()))
        {
            for ((_, family), file) in MARKERS.iter().zip(files).skip(1) {
                if file
                    .as_ref()
                    .is_ok_and(|meta| meta.is_file && !meta.is_symlink)
                {
                    project.0.insert(*family);
                }
            }
            match &files[0] {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(meta) if meta.is_file && !meta.is_symlink && meta.size <= MAX_MANIFEST_BYTES => {
                    project.0.extend(self.manifest(fs, &dirs[0], meta).await.0);
                }
                _ => {}
            }
            break;
        }
        project
    }

    async fn manifest(
        &self,
        fs: &dyn EnvironmentAccess,
        path: &PathUri,
        metadata: &FileMetadata,
    ) -> Project {
        let access = fs.cache_key();
        let cache = || {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some(entry) = cache()
            .iter()
            .find(|e| e.access == access && e.path == *path && e.metadata == *metadata)
        {
            return entry.project.clone();
        }
        let Ok(text) = fs
            .read_file_text(
                path,
                ReadFileOptions {
                    follow_symlinks: false,
                },
            )
            .await
        else {
            return Project::default();
        };
        if text.len() as u64 > MAX_MANIFEST_BYTES {
            return Project::default();
        }
        let project = Project::from_manifest(&text);
        let mut entries = cache();
        entries.retain(|e| e.path != *path || e.access != access);
        entries.push_front(Entry {
            path: path.clone(),
            access,
            metadata: metadata.clone(),
            project: project.clone(),
        });
        entries.truncate(16);
        project
    }
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
