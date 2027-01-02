//! Commits, files, folders and differences.

use crate::common::*;
use crate::git::{self, Entry, Files};
use crate::repo::check_branch;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const MAX_FILE: usize = 6 * 1024 * 1024;

fn path_of(raw: Option<&str>) -> R<String> {
    let raw = raw
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail("PathRequiredException", "a file path is required"))?;
    let path = raw.strip_prefix('/').unwrap_or(raw);
    let bad = path.is_empty()
        || path.len() > 4096
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == ".." || s == ".git");
    if bad {
        return Err(fail("InvalidPathException", format!("Invalid path: {raw}")));
    }
    Ok(path.to_string())
}

/// A folder as a prefix: empty for the root, else ending in `/`.
fn folder_of(raw: &str) -> R<String> {
    let trimmed = raw.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("{}/", path_of(Some(trimmed))?))
}

fn mode_of(v: &Value) -> R<Option<String>> {
    match v.as_str() {
        None => Ok(None),
        Some(m @ ("NORMAL" | "EXECUTABLE" | "SYMLINK")) => Ok(Some(m.to_string())),
        Some(m) => Err(fail(
            "InvalidFileModeException",
            format!("Invalid mode {m}"),
        )),
    }
}

/// Refuses a file where a folder is, and a folder where a file is.
fn check_layout(files: &Files, path: &str) -> R<()> {
    let below = format!("{path}/");
    if files
        .range(below.clone()..)
        .next()
        .is_some_and(|(k, _)| k.starts_with(&below))
    {
        return Err(fail(
            "FileNameConflictsWithDirectoryNameException",
            format!("{path} is a folder"),
        ));
    }
    for (i, _) in path.match_indices('/') {
        if files.contains_key(&path[..i]) {
            return Err(fail(
                "DirectoryNameConflictsWithFileNameException",
                format!("{} is a file", &path[..i]),
            ));
        }
    }
    Ok(())
}

fn no_empty_folders(body: &Value) -> R<()> {
    if body["keepEmptyFolders"] == true {
        return Err(fail(
            "InvalidDeletionParameterException",
            "MCLE does not keep empty folders; leave keepEmptyFolders false",
        ));
    }
    Ok(())
}

pub struct Author {
    pub name: String,
    pub email: String,
    pub message: String,
}

impl Author {
    pub fn read(body: &Value, name_member: &str, default_message: &str) -> R<Author> {
        let message = text(body, "commitMessage")
            .filter(|m| !m.is_empty())
            .unwrap_or(default_message);
        if message.len() > 256 * 1024 {
            return Err(fail(
                "CommitMessageLengthExceededException",
                "the commit message is too long",
            ));
        }
        let name = text(body, name_member).unwrap_or_default();
        let email = text(body, "email").unwrap_or_default();
        if name.len() > 256 || email.len() > 256 {
            return Err(fail(
                "NameLengthExceededException",
                "name or email too long",
            ));
        }
        if name.contains(['<', '>', '\n']) || email.contains(['<', '>', '\n']) {
            return Err(fail("InvalidEmailException", "invalid name or email"));
        }
        Ok(Author {
            name: name.to_string(),
            email: email.to_string(),
            message: message.to_string(),
        })
    }
}

/// What changed between two sets of files, by path.
pub fn changes<'a>(
    before: &'a Files,
    after: &'a Files,
) -> BTreeMap<&'a str, (Option<&'a Entry>, Option<&'a Entry>)> {
    let mut out = BTreeMap::new();
    for (path, e) in before {
        if after.get(path) != Some(e) {
            out.insert(path.as_str(), (Some(e), after.get(path)));
        }
    }
    for (path, e) in after {
        if !before.contains_key(path) {
            out.insert(path.as_str(), (None, Some(e)));
        }
    }
    out
}

impl Stores {
    pub fn commit_of(&self, req: &Req, repo: &Repo, id: &str) -> Option<Commit> {
        self.commits
            .get(&req.ctx.sandbox, &format!("{}/{id}", repo.id))
    }

    pub fn must_commit(&self, req: &Req, repo: &Repo, id: &str, code: &str) -> R<Commit> {
        if id.len() != 40 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(fail(
                "InvalidCommitIdException",
                format!("Invalid commit id {id}"),
            ));
        }
        self.commit_of(req, repo, id)
            .ok_or_else(|| fail(code, format!("commit {id} does not exist")))
    }

    /// A commit named by branch, `HEAD` or id.
    pub fn resolve(&self, req: &Req, repo: &Repo, specifier: Option<&str>) -> R<Commit> {
        let missing = || {
            fail(
                "CommitDoesNotExistException",
                format!("no commit {}", specifier.unwrap_or("HEAD")),
            )
        };
        let id = match specifier.filter(|s| *s != "HEAD") {
            Some(s) => self
                .branch_head(req, repo, s)
                .unwrap_or_else(|| s.to_string()),
            None => repo
                .default_branch
                .as_ref()
                .and_then(|b| self.branch_head(req, repo, b))
                .ok_or_else(missing)?,
        };
        self.commit_of(req, repo, &id).ok_or_else(missing)
    }

    pub fn store_blob(&self, req: &Req, repo: &Repo, data: &[u8]) -> R<String> {
        let id = git::object_id("blob", data);
        let key = format!("{}/{id}", repo.id);
        self.blobs.put(&req.ctx.sandbox, &key, &B64.encode(data))?;
        Ok(id)
    }

    fn blob(&self, req: &Req, repo: &Repo, id: &str) -> Option<String> {
        self.blobs
            .get(&req.ctx.sandbox, &format!("{}/{id}", repo.id))
    }

    /// Writes a commit; it moves no branch.
    pub fn write_commit(
        &self,
        req: &Req,
        repo: &Repo,
        files: Files,
        parents: Vec<String>,
        author: &Author,
    ) -> R<Commit> {
        let tree = git::tree_id(&files, "");
        let date = self.now() as i64;
        let mut object = format!("tree {tree}\n");
        for p in &parents {
            object.push_str(&format!("parent {p}\n"));
        }
        for role in ["author", "committer"] {
            object.push_str(&format!(
                "{role} {} <{}> {date} +0000\n",
                author.name, author.email
            ));
        }
        object.push_str(&format!("\n{}\n", author.message));
        let commit = Commit {
            id: git::object_id("commit", object.as_bytes()),
            tree,
            parents,
            message: author.message.clone(),
            author: author.name.clone(),
            email: author.email.clone(),
            date,
            files,
        };
        let key = format!("{}/{}", repo.id, commit.id);
        self.commits.put(&req.ctx.sandbox, &key, &commit)?;
        Ok(commit)
    }

    /// Moves `branch` to `commit`; triggers hear of it.
    pub fn advance(&self, req: &Req, repo: &mut Repo, branch: &str, commit: Option<&str>) -> R<()> {
        let old = self.branch_head(req, repo, branch);
        match commit {
            Some(c) => self.set_branch(req, repo, branch, c)?,
            None => {
                let key = format!("{}/{branch}", repo.id);
                self.branches.delete(&req.ctx.sandbox, &key);
            }
        }
        repo.default_branch
            .get_or_insert_with(|| branch.to_string());
        repo.modified = self.now();
        self.save_repo(req, repo)?;
        self.refresh_pulls(req, repo, branch)?;
        self.fire(req, repo, branch, old.as_deref(), commit);
        Ok(())
    }

    /// The branch's head a new commit goes on, checked against `parentCommitId`.
    fn parent(&self, req: &Req, repo: &Repo, body: &Value) -> R<(String, Option<Commit>)> {
        let branch = required(body, "branchName", "BranchNameRequiredException")?;
        check_branch(branch)?;
        let parent = text(body, "parentCommitId");
        match self.branch_head(req, repo, branch) {
            Some(head) => {
                let parent = parent.ok_or_else(|| {
                    fail(
                        "ParentCommitIdRequiredException",
                        "parentCommitId is required",
                    )
                })?;
                if parent != head {
                    self.must_commit(req, repo, parent, "ParentCommitDoesNotExistException")?;
                    return Err(fail(
                        "ParentCommitIdOutdatedException",
                        format!("the head of {branch} is {head}"),
                    ));
                }
                let commit = self.resolve(req, repo, Some(&head))?;
                Ok((branch.to_string(), Some(commit)))
            }
            // Only an empty repository gets its first branch from a commit.
            None if self.branch_names(req, repo).is_empty() && parent.is_none() => {
                Ok((branch.to_string(), None))
            }
            None => Err(fail(
                "BranchDoesNotExistException",
                format!("branch {branch} does not exist"),
            )),
        }
    }

    fn content(v: &Value) -> R<Vec<u8>> {
        let data = B64
            .decode(v.as_str().unwrap_or_default())
            .map_err(|_| fail("FileContentRequiredException", "file content is not base64"))?;
        if data.len() > MAX_FILE {
            return Err(fail(
                "FileContentSizeLimitExceededException",
                "a file may be at most 6 MB",
            ));
        }
        Ok(data)
    }

    pub fn put_file(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let (branch, head) = self.parent(req, &repo, body)?;
        let path = path_of(text(body, "filePath"))?;
        if body["fileContent"].is_null() {
            return Err(fail(
                "FileContentRequiredException",
                "fileContent is required",
            ));
        }
        let data = Self::content(&body["fileContent"])?;
        let mut files = head.as_ref().map(|c| c.files.clone()).unwrap_or_default();
        check_layout(&files, &path)?;
        let old = files.get(&path).cloned();
        let mode = mode_of(&body["fileMode"])?
            .or_else(|| old.as_ref().map(|e| e.mode.clone()))
            .unwrap_or_else(|| "NORMAL".into());
        let author = Author::read(body, "name", &format!("Added {path}"))?;
        let blob = self.store_blob(req, &repo, &data)?;
        let entry = Entry {
            blob: blob.clone(),
            mode,
        };
        if old.as_ref() == Some(&entry) {
            return Err(fail(
                "SameFileContentException",
                "the file already has that content",
            ));
        }
        files.insert(path, entry);
        let parents = head.iter().map(|c| c.id.clone()).collect();
        let commit = self.write_commit(req, &repo, files, parents, &author)?;
        self.advance(req, &mut repo, &branch, Some(&commit.id))?;
        Ok(json!({ "commitId": commit.id, "blobId": blob, "treeId": commit.tree }))
    }

    pub fn delete_file(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        no_empty_folders(body)?;
        required(body, "parentCommitId", "ParentCommitIdRequiredException")?;
        let (branch, head) = self.parent(req, &repo, body)?;
        let head =
            head.ok_or_else(|| fail("BranchDoesNotExistException", "the repository is empty"))?;
        let path = path_of(text(body, "filePath"))?;
        let mut files = head.files.clone();
        let old = files.remove(&path).ok_or_else(|| {
            fail(
                "FileDoesNotExistException",
                format!("{path} does not exist"),
            )
        })?;
        let author = Author::read(body, "name", &format!("Deleted {path}"))?;
        let commit = self.write_commit(req, &repo, files, vec![head.id], &author)?;
        self.advance(req, &mut repo, &branch, Some(&commit.id))?;
        Ok(json!({
            "commitId": commit.id, "blobId": old.blob, "treeId": commit.tree, "filePath": path,
        }))
    }

    pub fn create_commit(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        no_empty_folders(body)?;
        let (branch, head) = self.parent(req, &repo, body)?;
        let before = head.as_ref().map(|c| c.files.clone()).unwrap_or_default();
        let mut files = before.clone();
        let list = |m: &str| body[m].as_array().cloned().unwrap_or_default();
        let (puts, deletes, modes) = (list("putFiles"), list("deleteFiles"), list("setFileModes"));
        if puts.len() + deletes.len() + modes.len() > 100 {
            return Err(fail(
                "MaximumFileEntriesExceededException",
                "at most 100 file entries",
            ));
        }
        let missing = |p: &str| fail("FileDoesNotExistException", format!("{p} does not exist"));
        let mut touched = std::collections::BTreeSet::new();
        for d in &deletes {
            let path = path_of(d["filePath"].as_str())?;
            files.remove(&path).ok_or_else(|| missing(&path))?;
            touched.insert(path);
        }
        let mut blobs = Vec::new();
        for put in &puts {
            let path = path_of(put["filePath"].as_str())?;
            if !touched.insert(path.clone()) {
                return Err(fail(
                    "PutFileEntryConflictException",
                    format!("{path} is changed twice"),
                ));
            }
            let mode = mode_of(&put["fileMode"])?;
            let old_mode = before.get(&path).map(|e| e.mode.clone());
            let entry = match (put.get("fileContent"), put.get("sourceFile")) {
                (Some(_), Some(_)) => {
                    return Err(fail(
                        "FileContentAndSourceFileSpecifiedException",
                        "give content or a source file, not both",
                    ))
                }
                (Some(c), None) => {
                    let data = Self::content(c)?;
                    let blob = git::object_id("blob", &data);
                    blobs.push(data);
                    Entry {
                        blob,
                        mode: mode.or(old_mode).unwrap_or_else(|| "NORMAL".into()),
                    }
                }
                (None, Some(source)) => {
                    let from = path_of(source["filePath"].as_str())?;
                    let e = before.get(&from).ok_or_else(|| missing(&from))?;
                    if source["isMove"] == true {
                        files.remove(&from);
                        touched.insert(from);
                    }
                    Entry {
                        blob: e.blob.clone(),
                        mode: mode.unwrap_or_else(|| e.mode.clone()),
                    }
                }
                (None, None) => {
                    return Err(fail(
                        "SourceFileOrContentRequiredException",
                        format!("{path} needs content or a source file"),
                    ))
                }
            };
            check_layout(&files, &path)?;
            files.insert(path, entry);
        }
        for m in &modes {
            let path = path_of(m["filePath"].as_str())?;
            let mode = mode_of(&m["fileMode"])?
                .ok_or_else(|| fail("FileModeRequiredException", "fileMode is required"))?;
            files.get_mut(&path).ok_or_else(|| missing(&path))?.mode = mode;
        }
        if files == before && head.is_some() {
            return Err(fail("NoChangeException", "the commit would change nothing"));
        }
        let author = Author::read(body, "authorName", "Made changes")?;
        for data in &blobs {
            self.store_blob(req, &repo, data)?;
        }
        let parents = head.iter().map(|c| c.id.clone()).collect();
        let commit = self.write_commit(req, &repo, files, parents, &author)?;
        self.advance(req, &mut repo, &branch, Some(&commit.id))?;
        let (mut added, mut updated, mut deleted) = (Vec::new(), Vec::new(), Vec::new());
        for (path, (old, new)) in changes(&before, &commit.files) {
            let e = new.or(old);
            let out = json!({
                "absolutePath": path,
                "blobId": e.map(|e| e.blob.as_str()),
                "fileMode": e.map(|e| e.mode.as_str()),
            });
            match (old, new) {
                (None, _) => added.push(out),
                (_, None) => deleted.push(out),
                _ => updated.push(out),
            }
        }
        Ok(json!({
            "commitId": commit.id, "treeId": commit.tree,
            "filesAdded": added, "filesUpdated": updated, "filesDeleted": deleted,
        }))
    }

    pub fn create_branch(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let name = required(body, "branchName", "BranchNameRequiredException")?;
        check_branch(name)?;
        let id = required(body, "commitId", "CommitIdRequiredException")?;
        self.must_commit(req, &repo, id, "CommitDoesNotExistException")?;
        if self.branch_head(req, &repo, name).is_some() {
            return Err(fail(
                "BranchNameExistsException",
                format!("branch {name} already exists"),
            ));
        }
        self.advance(req, &mut repo, name, Some(id))?;
        Ok(json!({}))
    }

    pub fn delete_branch(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let name = required(body, "branchName", "BranchNameRequiredException")?;
        check_branch(name)?;
        let Some(head) = self.branch_head(req, &repo, name) else {
            return Ok(json!({}));
        };
        if repo.default_branch.as_deref() == Some(name) {
            return Err(fail(
                "DefaultBranchCannotBeDeletedException",
                "the default branch cannot be deleted",
            ));
        }
        self.advance(req, &mut repo, name, None)?;
        Ok(json!({ "deletedBranch": { "branchName": name, "commitId": head } }))
    }

    pub fn get_commit(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let id = required(body, "commitId", "CommitIdRequiredException")?;
        let c = self.must_commit(req, &repo, id, "CommitIdDoesNotExistException")?;
        Ok(json!({ "commit": c.json() }))
    }

    pub fn batch_get_commits(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let ids = body["commitIds"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| fail("CommitIdsListRequiredException", "commitIds is required"))?;
        if ids.len() > 100 {
            return Err(fail("CommitIdsLimitExceededException", "at most 100 ids"));
        }
        let (mut commits, mut errors) = (Vec::new(), Vec::new());
        for id in ids.iter().filter_map(Value::as_str) {
            match self.must_commit(req, &repo, id, "CommitIdDoesNotExistException") {
                Ok(c) => commits.push(c.json()),
                Err(e) => errors.push(json!({
                    "commitId": id, "errorCode": e.code, "errorMessage": e.message,
                })),
            }
        }
        Ok(json!({ "commits": commits, "errors": errors }))
    }

    pub fn get_file(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let path = path_of(text(body, "filePath"))?;
        let c = self.resolve(req, &repo, text(body, "commitSpecifier"))?;
        let e = c.files.get(&path).ok_or_else(|| {
            fail(
                "FileDoesNotExistException",
                format!("{path} does not exist"),
            )
        })?;
        let content = self.blob(req, &repo, &e.blob).unwrap_or_default();
        let size = B64.decode(&content).map_or(0, |b| b.len());
        Ok(json!({
            "commitId": c.id, "blobId": e.blob, "filePath": path, "fileMode": e.mode,
            "fileSize": size, "fileContent": content,
        }))
    }

    pub fn get_blob(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let id = required(body, "blobId", "BlobIdRequiredException")?;
        let content = self
            .blob(req, &repo, id)
            .ok_or_else(|| fail("BlobIdDoesNotExistException", format!("no blob {id}")))?;
        Ok(json!({ "content": content }))
    }

    pub fn get_folder(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let raw = required(body, "folderPath", "PathRequiredException")?;
        let prefix = folder_of(raw)?;
        let c = self.resolve(req, &repo, text(body, "commitSpecifier"))?;
        let mut folders = BTreeMap::new();
        let (mut files, mut links) = (Vec::new(), Vec::new());
        let mut any = false;
        for (path, e) in &c.files {
            let Some(rest) = path.strip_prefix(&prefix) else {
                continue;
            };
            any = true;
            match rest.split_once('/') {
                Some((name, _)) => {
                    let absolute = format!("{prefix}{name}");
                    let id = git::tree_id(&c.files, &format!("{absolute}/"));
                    folders.insert(
                        name.to_string(),
                        json!({ "treeId": id, "absolutePath": absolute, "relativePath": name }),
                    );
                }
                None => {
                    let out = json!({
                        "blobId": e.blob, "absolutePath": path, "relativePath": rest,
                        "fileMode": e.mode,
                    });
                    if e.mode == "SYMLINK" {
                        links.push(out);
                    } else {
                        files.push(out);
                    }
                }
            }
        }
        if !any && !prefix.is_empty() {
            return Err(fail(
                "FolderDoesNotExistException",
                format!("{raw} does not exist"),
            ));
        }
        Ok(json!({
            "commitId": c.id,
            "folderPath": prefix.trim_end_matches('/'),
            "treeId": git::tree_id(&c.files, &prefix),
            "subFolders": folders.into_values().collect::<Vec<_>>(),
            "files": files,
            "symbolicLinks": links,
            "subModules": [],
        }))
    }

    pub fn get_differences(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let after = required(body, "afterCommitSpecifier", "CommitRequiredException")?;
        let after = self.resolve(req, &repo, Some(after))?;
        let before = match text(body, "beforeCommitSpecifier") {
            Some(s) => self.resolve(req, &repo, Some(s))?.files,
            None => Files::new(),
        };
        let mut filters = Vec::new();
        for member in ["beforePath", "afterPath"] {
            if let Some(p) = text(body, member) {
                let p = p.trim_matches('/').to_string();
                let known = |files: &Files| {
                    p.is_empty()
                        || files.contains_key(&p)
                        || files.keys().any(|k| k.starts_with(&format!("{p}/")))
                };
                if !known(&before) && !known(&after.files) {
                    return Err(fail("PathDoesNotExistException", format!("no path {p}")));
                }
                filters.push(p);
            }
        }
        let wanted = |path: &str| {
            filters.is_empty()
                || filters
                    .iter()
                    .any(|f| f.is_empty() || path == f || path.starts_with(&format!("{f}/")))
        };
        let all: Vec<Value> = changes(&before, &after.files)
            .into_iter()
            .filter(|(path, _)| wanted(path))
            .map(|(path, (old, new))| {
                let mut out = json!({ "changeType": match (old, new) {
                    (None, _) => "A",
                    (_, None) => "D",
                    _ => "M",
                }});
                if let Some(e) = old {
                    out["beforeBlob"] = entry_json(path, e);
                }
                if let Some(e) = new {
                    out["afterBlob"] = entry_json(path, e);
                }
                out
            })
            .collect();
        let (items, next) = page(all, body, "MaxResults", 400)?;
        Ok(with(json!({ "differences": items }), "NextToken", next))
    }
}

impl Stores {
    pub fn blob_size(&self, req: &Req, repo: &Repo, id: &str) -> usize {
        self.blob(req, repo, id)
            .and_then(|b| B64.decode(b).ok())
            .map_or(0, |b| b.len())
    }
}
