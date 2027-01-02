//! Merging at the level of whole files.

use crate::common::*;
use crate::files::{changes, Author};
use crate::git::{Entry, Files};
use serde_json::{json, Value};
use std::collections::{BTreeSet, VecDeque};

#[derive(Clone, Copy, PartialEq)]
pub enum MergeKind {
    FastForward,
    Squash,
    ThreeWay,
}

impl MergeKind {
    pub fn name(self) -> &'static str {
        match self {
            MergeKind::FastForward => "FAST_FORWARD_MERGE",
            MergeKind::Squash => "SQUASH_MERGE",
            MergeKind::ThreeWay => "THREE_WAY_MERGE",
        }
    }

    pub fn of_op(op: &str) -> MergeKind {
        if op.ends_with("FastForward") {
            MergeKind::FastForward
        } else if op.ends_with("Squash") {
            MergeKind::Squash
        } else {
            MergeKind::ThreeWay
        }
    }
}

/// Which side wins a conflict, if the request says.
fn strategy(body: &Value) -> R<Option<&'static str>> {
    if body["conflictDetailLevel"].as_str() == Some("LINE_LEVEL") {
        return Err(fail(
            "InvalidConflictDetailLevelException",
            "MCLE merges at FILE_LEVEL only",
        ));
    }
    if !body["conflictResolution"].is_null() {
        return Err(fail(
            "InvalidConflictResolutionException",
            "MCLE does not support conflictResolution; commit the resolution to the source",
        ));
    }
    match text(body, "conflictResolutionStrategy") {
        None | Some("NONE") => Ok(None),
        Some("ACCEPT_SOURCE") => Ok(Some("source")),
        Some("ACCEPT_DESTINATION") => Ok(Some("destination")),
        Some(other) => Err(fail(
            "InvalidConflictResolutionStrategyException",
            format!("MCLE does not support {other}"),
        )),
    }
}

/// The merged files, or the paths both sides changed differently.
pub fn merge_files(
    base: &Files,
    source: &Files,
    destination: &Files,
    prefer: Option<&str>,
) -> Result<Files, Vec<String>> {
    let paths: BTreeSet<&String> = base
        .keys()
        .chain(source.keys())
        .chain(destination.keys())
        .collect();
    let mut out = Files::new();
    let mut conflicts = Vec::new();
    for path in paths {
        let (b, s, d) = (base.get(path), source.get(path), destination.get(path));
        let pick: Option<&Entry> = if s == d || s == b {
            d
        } else if d == b {
            s
        } else {
            match prefer {
                Some("source") => s,
                Some(_) => d,
                None => {
                    conflicts.push(path.clone());
                    None
                }
            }
        };
        if let Some(e) = pick {
            out.insert(path.clone(), e.clone());
        }
    }
    // A file on one side where the other made a folder.
    for path in out.keys() {
        for (i, _) in path.match_indices('/') {
            if out.contains_key(&path[..i]) && !conflicts.iter().any(|c| c == &path[..i]) {
                conflicts.push(path[..i].to_string());
            }
        }
    }
    if conflicts.is_empty() {
        Ok(out)
    } else {
        Err(conflicts)
    }
}

impl Stores {
    fn ancestors(&self, req: &Req, repo: &Repo, from: &Commit) -> Vec<String> {
        let mut seen = BTreeSet::from([from.id.clone()]);
        let mut queue = VecDeque::from([from.id.clone()]);
        let mut out = Vec::new();
        while let Some(id) = queue.pop_front() {
            if let Some(c) = self.commit_of(req, repo, &id) {
                for p in c.parents {
                    if seen.insert(p.clone()) {
                        queue.push_back(p);
                    }
                }
            }
            out.push(id);
        }
        out
    }

    /// The nearest common ancestor.
    pub fn merge_base(&self, req: &Req, repo: &Repo, a: &Commit, b: &Commit) -> Option<Commit> {
        let theirs: BTreeSet<String> = self.ancestors(req, repo, b).into_iter().collect();
        self.ancestors(req, repo, a)
            .into_iter()
            .find(|id| theirs.contains(id))
            .and_then(|id| self.commit_of(req, repo, &id))
    }

    fn pair(&self, req: &Req, repo: &Repo, body: &Value) -> R<(Commit, Commit)> {
        let source = required(body, "sourceCommitSpecifier", "CommitRequiredException")?;
        let destination = required(
            body,
            "destinationCommitSpecifier",
            "CommitRequiredException",
        )?;
        Ok((
            self.resolve(req, repo, Some(source))?,
            self.resolve(req, repo, Some(destination))?,
        ))
    }

    /// Makes the commit that merging `source` into `destination` leaves on the destination.
    pub fn merge_commit(
        &self,
        req: &Req,
        repo: &Repo,
        source: &Commit,
        destination: &Commit,
        how: MergeKind,
        body: &Value,
    ) -> R<Commit> {
        let base = self.merge_base(req, repo, source, destination);
        if how == MergeKind::FastForward {
            if base.map(|b| b.id).as_ref() != Some(&destination.id) {
                return Err(fail(
                    "ManualMergeRequiredException",
                    "the destination is not an ancestor of the source",
                ));
            }
            return Ok(source.clone());
        }
        let prefer = strategy(body)?;
        if body["keepEmptyFolders"] == true {
            return Err(fail(
                "InvalidDeletionParameterException",
                "MCLE does not keep empty folders",
            ));
        }
        let base = base.map(|b| b.files).unwrap_or_default();
        let files = merge_files(&base, &source.files, &destination.files, prefer).map_err(|c| {
            fail(
                "ManualMergeRequiredException",
                format!("conflicting changes to {}", c.join(", ")),
            )
        })?;
        let author = Author::read(body, "authorName", "Merge")?;
        let mut parents = vec![destination.id.clone()];
        if how == MergeKind::ThreeWay {
            parents.push(source.id.clone());
        }
        self.write_commit(req, repo, files, parents, &author)
    }

    pub fn merge_branches(&self, req: &Req, body: &Value, how: MergeKind) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let (source, destination) = self.pair(req, &repo, body)?;
        let target = match text(body, "targetBranch") {
            Some(t) => t,
            None => text(body, "destinationCommitSpecifier").unwrap_or_default(),
        };
        let head = self.branch(req, &repo, target)?;
        if head != destination.id {
            return Err(fail(
                "ConcurrentReferenceUpdateException",
                format!("{target} is not at the destination commit"),
            ));
        }
        let commit = self.merge_commit(req, &repo, &source, &destination, how, body)?;
        self.advance(req, &mut repo, target, Some(&commit.id))?;
        Ok(json!({ "commitId": commit.id, "treeId": commit.tree }))
    }

    pub fn merge_options(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let (source, destination) = self.pair(req, &repo, body)?;
        let prefer = strategy(body)?;
        let base = self.merge_base(req, &repo, &source, &destination);
        let files = base.as_ref().map(|b| b.files.clone()).unwrap_or_default();
        let mut options = Vec::new();
        if base.as_ref().is_some_and(|b| b.id == destination.id) {
            options.push(MergeKind::FastForward.name());
        }
        if merge_files(&files, &source.files, &destination.files, prefer).is_ok() {
            options.extend([MergeKind::Squash.name(), MergeKind::ThreeWay.name()]);
        }
        Ok(json!({
            "mergeOptions": options,
            "sourceCommitId": source.id,
            "destinationCommitId": destination.id,
            "baseCommitId": base.map(|b| b.id).unwrap_or_default(),
        }))
    }

    pub fn merge_conflicts(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let (source, destination) = self.pair(req, &repo, body)?;
        let how = required(body, "mergeOption", "MergeOptionRequiredException")?;
        if !["FAST_FORWARD_MERGE", "SQUASH_MERGE", "THREE_WAY_MERGE"].contains(&how) {
            return Err(fail("InvalidMergeOptionException", "Invalid mergeOption"));
        }
        let prefer = strategy(body)?;
        let base = self.merge_base(req, &repo, &source, &destination);
        let base_files = base.as_ref().map(|b| b.files.clone()).unwrap_or_default();
        let conflicts = merge_files(&base_files, &source.files, &destination.files, prefer)
            .err()
            .unwrap_or_default();
        let mergeable = if how == "FAST_FORWARD_MERGE" {
            base.as_ref().is_some_and(|b| b.id == destination.id)
        } else {
            conflicts.is_empty()
        };
        let ours = changes(&base_files, &source.files);
        let theirs = changes(&base_files, &destination.files);
        let change = |pair: Option<&(Option<&Entry>, Option<&Entry>)>| match pair {
            Some((None, _)) => "A",
            Some((_, None)) => "D",
            _ => "M",
        };
        let size = |e: Option<&Entry>| e.map_or(0, |e| self.blob_size(req, &repo, &e.blob));
        let listed: Vec<Value> = conflicts
            .iter()
            .map(|path| {
                let (b, s, d) = (
                    base_files.get(path),
                    source.files.get(path),
                    destination.files.get(path),
                );
                let mode = |e: Option<&Entry>| e.map(|e| e.mode.clone());
                json!({
                    "filePath": path,
                    "fileSizes": { "source": size(s), "destination": size(d), "base": size(b) },
                    "fileModes": { "source": mode(s), "destination": mode(d), "base": mode(b) },
                    "numberOfConflicts": 1,
                    "contentConflict": s.map(|e| &e.blob) != d.map(|e| &e.blob),
                    "fileModeConflict": s.map(|e| &e.mode) != d.map(|e| &e.mode),
                    "objectTypeConflict": false,
                    "mergeOperations": {
                        "source": change(ours.get(path.as_str())),
                        "destination": change(theirs.get(path.as_str())),
                    },
                })
            })
            .collect();
        let (items, next) = page(listed, body, "maxConflictFiles", 1000)?;
        Ok(with(
            json!({
                "mergeable": mergeable,
                "destinationCommitId": destination.id,
                "sourceCommitId": source.id,
                "baseCommitId": base.map(|b| b.id).unwrap_or_default(),
                "conflictMetadataList": items,
            }),
            "nextToken",
            next,
        ))
    }
}
