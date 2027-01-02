//! Repositories, branches and tags.

use crate::common::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

fn check_name(name: &str) -> R<()> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.ends_with(".git")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if !ok {
        return Err(fail(
            "InvalidRepositoryNameException",
            format!("Invalid repository name: {name}"),
        ));
    }
    Ok(())
}

pub fn check_branch(name: &str) -> R<()> {
    let ok = !name.is_empty()
        && name.len() <= 256
        && name != "HEAD"
        && !name.starts_with(['/', '-'])
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && !name
            .chars()
            .any(|c| c.is_ascii_control() || " ~^:?*[\\".contains(c));
    if !ok {
        return Err(fail(
            "InvalidBranchNameException",
            format!("Invalid branch name: {name}"),
        ));
    }
    Ok(())
}

fn description(body: &Value) -> R<Option<String>> {
    match text(body, "repositoryDescription") {
        Some(d) if d.chars().count() > 1000 => Err(fail(
            "InvalidRepositoryDescriptionException",
            "the description is longer than 1000 characters",
        )),
        d => Ok(d.map(str::to_string)),
    }
}

fn tags_of(value: &Value, tags: &mut BTreeMap<String, String>) -> R<()> {
    for (k, v) in value.as_object().into_iter().flatten() {
        let v = v.as_str().unwrap_or_default();
        if k.starts_with("aws:") {
            return Err(fail(
                "InvalidSystemTagUsageException",
                "tag keys may not start with aws:",
            ));
        }
        if k.is_empty() || k.len() > 128 || v.len() > 256 {
            return Err(fail("InvalidTagsMapException", "Invalid tag"));
        }
        tags.insert(k.clone(), v.to_string());
    }
    if tags.len() > 50 {
        return Err(fail("TooManyTagsException", "at most 50 tags"));
    }
    Ok(())
}

impl Stores {
    fn repo_key(req: &Req, name: &str) -> String {
        format!("{}{name}", req.prefix())
    }

    pub fn repo_named(&self, req: &Req, name: &str) -> R<Repo> {
        check_name(name)?;
        self.repos
            .get(&req.ctx.sandbox, &Self::repo_key(req, name))
            .ok_or_else(|| {
                fail(
                    "RepositoryDoesNotExistException",
                    format!("{name} does not exist"),
                )
            })
    }

    /// The repository the request's `repositoryName` names.
    pub fn repo(&self, req: &Req, body: &Value) -> R<Repo> {
        let name = required(body, "repositoryName", "RepositoryNameRequiredException")?;
        self.repo_named(req, name)
    }

    pub fn save_repo(&self, req: &Req, repo: &Repo) -> R<()> {
        let key = Self::repo_key(req, &repo.name);
        self.repos.put(&req.ctx.sandbox, &key, repo)
    }

    fn metadata(&self, req: &Req, r: &Repo) -> Value {
        let host = format!("git-codecommit.{}.amazonaws.com", req.region);
        let mut out = json!({
            "accountId": req.account,
            "repositoryId": r.id,
            "repositoryName": r.name,
            "creationDate": r.created,
            "lastModifiedDate": r.modified,
            "cloneUrlHttp": format!("https://{host}/v1/repos/{}", r.name),
            "cloneUrlSsh": format!("ssh://{host}/v1/repos/{}", r.name),
            "Arn": req.arn(&r.name),
        });
        if let Some(d) = &r.description {
            out["repositoryDescription"] = json!(d);
        }
        if let Some(b) = &r.default_branch {
            out["defaultBranch"] = json!(b);
        }
        out
    }

    pub fn branch_head(&self, req: &Req, repo: &Repo, name: &str) -> Option<String> {
        self.branches
            .get(&req.ctx.sandbox, &format!("{}/{name}", repo.id))
    }

    pub fn set_branch(&self, req: &Req, repo: &Repo, name: &str, commit: &str) -> R<()> {
        let key = format!("{}/{name}", repo.id);
        self.branches
            .put(&req.ctx.sandbox, &key, &commit.to_string())
    }

    pub fn branch_names(&self, req: &Req, repo: &Repo) -> Vec<String> {
        let prefix = format!("{}/", repo.id);
        let mut names: Vec<String> = self
            .branches
            .list(&req.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, _)| k[prefix.len()..].to_string())
            .collect();
        names.sort();
        names
    }

    /// An existing branch's head.
    pub fn branch(&self, req: &Req, repo: &Repo, name: &str) -> R<String> {
        check_branch(name)?;
        self.branch_head(req, repo, name).ok_or_else(|| {
            fail(
                "BranchDoesNotExistException",
                format!("branch {name} does not exist"),
            )
        })
    }

    pub fn create_repository(&self, req: &Req, body: &Value) -> R<Value> {
        let name = required(body, "repositoryName", "RepositoryNameRequiredException")?;
        check_name(name)?;
        if body.get("kmsKeyId").is_some_and(|v| !v.is_null()) {
            return Err(fail(
                "EncryptionKeyInvalidUsageException",
                "MCLE does not encrypt repositories with a customer key; leave kmsKeyId unset",
            ));
        }
        let now = self.now();
        let mut repo = Repo {
            id: self.host.ids.uuid().to_string(),
            name: name.to_string(),
            description: description(body)?,
            default_branch: None,
            created: now,
            modified: now,
            tags: BTreeMap::new(),
            triggers: Vec::new(),
            triggers_id: String::new(),
        };
        tags_of(&body["tags"], &mut repo.tags)?;
        let key = Self::repo_key(req, name);
        if self.repos.get(&req.ctx.sandbox, &key).is_some() {
            return Err(fail(
                "RepositoryNameExistsException",
                format!("Repository named {name} already exists"),
            ));
        }
        self.repos.put(&req.ctx.sandbox, &key, &repo)?;
        Ok(json!({ "repositoryMetadata": self.metadata(req, &repo) }))
    }

    pub fn get_repository(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        Ok(json!({ "repositoryMetadata": self.metadata(req, &repo) }))
    }

    pub fn batch_get_repositories(&self, req: &Req, body: &Value) -> R<Value> {
        let names = body["repositoryNames"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| {
                fail(
                    "RepositoryNamesRequiredException",
                    "repositoryNames is required",
                )
            })?;
        if names.len() > 100 {
            return Err(fail(
                "MaximumRepositoryNamesExceededException",
                "at most 100 repository names",
            ));
        }
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for name in names.iter().filter_map(Value::as_str) {
            check_name(name)?;
            match self.repo_named(req, name) {
                Ok(r) => found.push(self.metadata(req, &r)),
                Err(_) => missing.push(name),
            }
        }
        Ok(json!({ "repositories": found, "repositoriesNotFound": missing }))
    }

    pub fn list_repositories(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repos: Vec<Repo> = self
            .repos
            .list(&req.ctx.sandbox, &req.prefix())
            .into_iter()
            .map(|(_, r)| r)
            .collect();
        match text(body, "sortBy") {
            None | Some("repositoryName") => repos.sort_by(|a, b| a.name.cmp(&b.name)),
            Some("lastModifiedDate") => repos.sort_by(|a, b| a.modified.total_cmp(&b.modified)),
            Some(_) => return Err(fail("InvalidSortByException", "Invalid sortBy")),
        }
        match text(body, "order") {
            None | Some("ascending") => {}
            Some("descending") => repos.reverse(),
            Some(_) => return Err(fail("InvalidOrderException", "Invalid order")),
        }
        let (repos, next) = page(repos, body, "-", 1000)?;
        let out: Vec<Value> = repos
            .iter()
            .map(|r| json!({ "repositoryName": r.name, "repositoryId": r.id }))
            .collect();
        Ok(with(json!({ "repositories": out }), "nextToken", next))
    }

    pub fn update_repository_name(&self, req: &Req, body: &Value) -> R<Value> {
        let old = required(body, "oldName", "RepositoryNameRequiredException")?;
        let new = required(body, "newName", "RepositoryNameRequiredException")?;
        let mut repo = self.repo_named(req, old)?;
        check_name(new)?;
        if old == new {
            return Ok(json!({}));
        }
        if self.repo_named(req, new).is_ok() {
            return Err(fail(
                "RepositoryNameExistsException",
                format!("Repository named {new} already exists"),
            ));
        }
        self.repos
            .delete(&req.ctx.sandbox, &Self::repo_key(req, old));
        repo.name = new.to_string();
        repo.modified = self.now();
        self.save_repo(req, &repo)?;
        Ok(json!({}))
    }

    pub fn update_repository_description(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        repo.description = description(body)?;
        repo.modified = self.now();
        self.save_repo(req, &repo)?;
        Ok(json!({}))
    }

    pub fn delete_repository(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = match self.repo(req, body) {
            Ok(r) => r,
            Err(e) if e.code == "RepositoryDoesNotExistException" => return Ok(json!({})),
            Err(e) => return Err(e),
        };
        let sandbox = &req.ctx.sandbox;
        let prefix = format!("{}/", repo.id);
        for (k, _) in self.branches.list(sandbox, &prefix) {
            self.branches.delete(sandbox, &k);
        }
        for (k, _) in self.commits.list(sandbox, &prefix) {
            self.commits.delete(sandbox, &k);
        }
        for (k, _) in self.blobs.list(sandbox, &prefix) {
            self.blobs.delete(sandbox, &k);
        }
        for (k, c) in self.comments.list(sandbox, &req.prefix()) {
            if c["repositoryId"] == repo.id.as_str() {
                self.comments.delete(sandbox, &k);
            }
        }
        for (k, pr) in self.pulls.list(sandbox, &req.prefix()) {
            if pr["repositoryId"] == repo.id.as_str() {
                self.pulls.delete(sandbox, &k);
            }
        }
        self.repos.delete(sandbox, &Self::repo_key(req, &repo.name));
        Ok(json!({ "repositoryId": repo.id }))
    }

    pub fn update_default_branch(&self, req: &Req, body: &Value) -> R<Value> {
        let mut repo = self.repo(req, body)?;
        let name = required(body, "defaultBranchName", "BranchNameRequiredException")?;
        self.branch(req, &repo, name)?;
        repo.default_branch = Some(name.to_string());
        repo.modified = self.now();
        self.save_repo(req, &repo)?;
        Ok(json!({}))
    }

    pub fn get_branch(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let name = required(body, "branchName", "BranchNameRequiredException")?;
        let head = self.branch(req, &repo, name)?;
        Ok(json!({ "branch": { "branchName": name, "commitId": head } }))
    }

    pub fn list_branches(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let (names, next) = page(self.branch_names(req, &repo), body, "-", 1000)?;
        Ok(with(json!({ "branches": names }), "nextToken", next))
    }

    pub fn tag_resource(&self, req: &Req, body: &Value, op: &str) -> R<Value> {
        let arn = required(body, "resourceArn", "ResourceArnRequiredException")?;
        let name = arn
            .strip_prefix(&req.arn(""))
            .ok_or_else(|| fail("InvalidResourceArnException", format!("Invalid ARN: {arn}")))?;
        let mut repo = self.repo_named(req, name)?;
        match op {
            "TagResource" => {
                if !body["tags"].is_object() {
                    return Err(fail("TagsMapRequiredException", "tags is required"));
                }
                tags_of(&body["tags"], &mut repo.tags)?;
            }
            "UntagResource" => {
                let keys = body["tagKeys"]
                    .as_array()
                    .ok_or_else(|| fail("TagKeysListRequiredException", "tagKeys is required"))?;
                for k in keys.iter().filter_map(Value::as_str) {
                    repo.tags.remove(k);
                }
            }
            _ => {
                let tags: Map<String, Value> = repo
                    .tags
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                return Ok(json!({ "tags": tags }));
            }
        }
        self.save_repo(req, &repo)?;
        Ok(json!({}))
    }
}
