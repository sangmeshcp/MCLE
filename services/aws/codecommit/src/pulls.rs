//! Pull requests and comments.

use crate::common::*;
use crate::git;
use crate::merge::MergeKind;
use serde_json::{json, Value};

const STATUSES: [&str; 2] = ["OPEN", "CLOSED"];

fn revision(source: &str, destination: &str) -> String {
    git::object_id("blob", format!("{source} {destination}").as_bytes())
}

fn title(body: &Value) -> R<String> {
    let t = required(body, "title", "TitleRequiredException")?;
    if t.chars().count() > 150 {
        return Err(fail("InvalidTitleException", "the title is too long"));
    }
    Ok(t.to_string())
}

fn check_description(d: &str) -> R<()> {
    if d.chars().count() > 10240 {
        return Err(fail(
            "InvalidDescriptionException",
            "the description is too long",
        ));
    }
    Ok(())
}

impl Stores {
    fn pull(&self, req: &Req, body: &Value) -> R<(String, Value)> {
        let id = required(body, "pullRequestId", "PullRequestIdRequiredException")?;
        if !id.chars().all(|c| c.is_ascii_digit()) {
            return Err(fail(
                "InvalidPullRequestIdException",
                "Invalid pull request id",
            ));
        }
        let key = format!("{}{id}", req.prefix());
        let pr = self.pulls.get(&req.ctx.sandbox, &key).ok_or_else(|| {
            fail(
                "PullRequestDoesNotExistException",
                format!("pull request {id} does not exist"),
            )
        })?;
        Ok((key, pr))
    }

    fn repo_by_id(&self, req: &Req, id: &str) -> Option<Repo> {
        self.repos
            .list(&req.ctx.sandbox, &req.prefix())
            .into_iter()
            .map(|(_, r)| r)
            .find(|r| r.id == id)
    }

    fn pull_json(&self, req: &Req, pr: &Value) -> Value {
        let name = self
            .repo_by_id(req, pr["repositoryId"].as_str().unwrap_or_default())
            .map(|r| r.name);
        let merged = &pr["merge"];
        let metadata = if merged.is_null() {
            json!({ "isMerged": false })
        } else {
            merged.clone()
        };
        json!({
            "pullRequestId": pr["id"],
            "title": pr["title"],
            "description": pr["description"],
            "lastActivityDate": pr["activity"],
            "creationDate": pr["created"],
            "pullRequestStatus": pr["status"],
            "authorArn": pr["author"],
            "clientRequestToken": pr["token"],
            "revisionId": revision(
                pr["sourceCommit"].as_str().unwrap_or_default(),
                pr["destinationCommit"].as_str().unwrap_or_default(),
            ),
            "approvalRules": [],
            "pullRequestTargets": [{
                "repositoryName": name,
                "sourceReference": format!("refs/heads/{}", pr["source"].as_str().unwrap_or_default()),
                "destinationReference":
                    format!("refs/heads/{}", pr["destination"].as_str().unwrap_or_default()),
                "sourceCommit": pr["sourceCommit"],
                "destinationCommit": pr["destinationCommit"],
                "mergeBase": pr["mergeBase"],
                "mergeMetadata": metadata,
            }],
        })
    }

    /// Open pull requests follow their branches.
    pub fn refresh_pulls(&self, req: &Req, repo: &Repo, branch: &str) -> R<()> {
        for (key, mut pr) in self.pulls.list(&req.ctx.sandbox, &req.prefix()) {
            let touches = pr["source"] == branch || pr["destination"] == branch;
            if pr["repositoryId"] != repo.id.as_str() || pr["status"] != "OPEN" || !touches {
                continue;
            }
            let head = |member: &str| {
                let name = pr[member].as_str().unwrap_or_default();
                let head = self.branch_head(req, repo, name)?;
                self.commit_of(req, repo, &head)
            };
            let (Some(source), Some(destination)) = (head("source"), head("destination")) else {
                continue;
            };
            let base = self.merge_base(req, repo, &source, &destination);
            pr["sourceCommit"] = json!(source.id);
            pr["destinationCommit"] = json!(destination.id);
            pr["mergeBase"] = json!(base.map(|b| b.id));
            pr["activity"] = json!(self.now());
            self.pulls.put(&req.ctx.sandbox, &key, &pr)?;
        }
        Ok(())
    }

    pub fn create_pull_request(&self, req: &Req, body: &Value) -> R<Value> {
        let title = title(body)?;
        let description = text(body, "description").unwrap_or_default();
        check_description(description)?;
        let targets = body["targets"]
            .as_array()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| fail("TargetsRequiredException", "targets is required"))?;
        if targets.len() > 1 {
            return Err(fail(
                "MultipleRepositoriesInPullRequestException",
                "a pull request has one target",
            ));
        }
        let target = &targets[0];
        let repo = self.repo(req, target)?;
        let branch = |r: &str| r.strip_prefix("refs/heads/").unwrap_or(r).to_string();
        let source = branch(required(
            target,
            "sourceReference",
            "ReferenceNameRequiredException",
        )?);
        let destination = text(target, "destinationReference")
            .map(branch)
            .or_else(|| repo.default_branch.clone())
            .unwrap_or_default();
        let head = |name: &str| -> R<Commit> {
            let head = self.branch_head(req, &repo, name).ok_or_else(|| {
                fail(
                    "ReferenceDoesNotExistException",
                    format!("branch {name} does not exist"),
                )
            })?;
            self.resolve(req, &repo, Some(&head))
        };
        let (from, into) = (head(&source)?, head(&destination)?);
        if source == destination {
            return Err(fail(
                "SourceAndDestinationAreSameException",
                "source and destination are the same",
            ));
        }
        let token = text(body, "clientRequestToken").map(str::to_string);
        let all = self.pulls.list(&req.ctx.sandbox, &req.prefix());
        if let Some(token) = &token {
            if let Some((_, pr)) = all.iter().find(|(_, p)| p["token"] == token.as_str()) {
                let same = pr["repositoryId"] == repo.id.as_str()
                    && pr["source"] == source.as_str()
                    && pr["destination"] == destination.as_str()
                    && pr["title"] == title.as_str()
                    && pr["description"] == description;
                if !same {
                    return Err(fail(
                        "IdempotencyParameterMismatchException",
                        "the token was used for a different request",
                    ));
                }
                return Ok(json!({ "pullRequest": self.pull_json(req, pr) }));
            }
        }
        let number = all
            .iter()
            .filter_map(|(_, p)| p["id"].as_str()?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let base = self.merge_base(req, &repo, &from, &into);
        let now = self.now();
        let pr = json!({
            "id": number.to_string(),
            "repositoryId": repo.id,
            "title": title,
            "description": description,
            "status": "OPEN",
            "author": req.caller(),
            "created": now,
            "activity": now,
            "source": source,
            "destination": destination,
            "sourceCommit": from.id,
            "destinationCommit": into.id,
            "mergeBase": base.map(|b| b.id),
            "token": token.unwrap_or_else(|| self.host.ids.uuid().to_string()),
        });
        let key = format!("{}{number}", req.prefix());
        self.pulls.put(&req.ctx.sandbox, &key, &pr)?;
        Ok(json!({ "pullRequest": self.pull_json(req, &pr) }))
    }

    pub fn get_pull_request(&self, req: &Req, body: &Value) -> R<Value> {
        let (_, pr) = self.pull(req, body)?;
        Ok(json!({ "pullRequest": self.pull_json(req, &pr) }))
    }

    pub fn list_pull_requests(&self, req: &Req, body: &Value) -> R<Value> {
        let repo = self.repo(req, body)?;
        let status = text(body, "pullRequestStatus");
        if status.is_some_and(|s| !STATUSES.contains(&s)) {
            return Err(fail("InvalidPullRequestStatusException", "Invalid status"));
        }
        let author = text(body, "authorArn");
        let mut ids: Vec<u64> = self
            .pulls
            .list(&req.ctx.sandbox, &req.prefix())
            .into_iter()
            .filter(|(_, p)| {
                p["repositoryId"] == repo.id.as_str()
                    && status.is_none_or(|s| p["status"] == s)
                    && author.is_none_or(|a| p["author"] == a)
            })
            .filter_map(|(_, p)| p["id"].as_str()?.parse().ok())
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
        let (items, next) = page(ids, body, "maxResults", 1000)?;
        Ok(with(json!({ "pullRequestIds": items }), "nextToken", next))
    }

    pub fn update_pull_request(&self, req: &Req, body: &Value, op: &str) -> R<Value> {
        let (key, mut pr) = self.pull(req, body)?;
        match op {
            "UpdatePullRequestTitle" => pr["title"] = json!(title(body)?),
            "UpdatePullRequestDescription" => {
                let d = text(body, "description").unwrap_or_default();
                check_description(d)?;
                pr["description"] = json!(d);
            }
            _ => {
                let status = required(
                    body,
                    "pullRequestStatus",
                    "PullRequestStatusRequiredException",
                )?;
                if !STATUSES.contains(&status) {
                    return Err(fail("InvalidPullRequestStatusException", "Invalid status"));
                }
                if pr["status"] != "OPEN" || status != "CLOSED" {
                    return Err(fail(
                        "InvalidPullRequestStatusUpdateException",
                        "only an open pull request can be closed",
                    ));
                }
                pr["status"] = json!(status);
            }
        }
        pr["activity"] = json!(self.now());
        self.pulls.put(&req.ctx.sandbox, &key, &pr)?;
        Ok(json!({ "pullRequest": self.pull_json(req, &pr) }))
    }

    pub fn merge_pull_request(&self, req: &Req, body: &Value, how: MergeKind) -> R<Value> {
        let (key, pr) = self.pull(req, body)?;
        let mut repo = self.repo(req, body)?;
        if pr["repositoryId"] != repo.id.as_str() {
            return Err(fail(
                "RepositoryNotAssociatedWithPullRequestException",
                "the pull request is on another repository",
            ));
        }
        if pr["status"] != "OPEN" {
            return Err(fail(
                "PullRequestAlreadyClosedException",
                "the pull request is closed",
            ));
        }
        let head = |member: &str| -> R<Commit> {
            let name = pr[member].as_str().unwrap_or_default();
            let head = self.branch_head(req, &repo, name).ok_or_else(|| {
                fail(
                    "ReferenceDoesNotExistException",
                    format!("branch {name} does not exist"),
                )
            })?;
            self.resolve(req, &repo, Some(&head))
        };
        let (from, into) = (head("source")?, head("destination")?);
        if text(body, "sourceCommitId").is_some_and(|c| c != from.id) {
            return Err(fail(
                "TipOfSourceReferenceIsDifferentException",
                "the source branch has moved",
            ));
        }
        let commit = self.merge_commit(req, &repo, &from, &into, how, body)?;
        let mut done = pr.clone();
        done["status"] = json!("CLOSED");
        done["activity"] = json!(self.now());
        done["merge"] = json!({
            "isMerged": true,
            "mergedBy": req.caller(),
            "mergeCommitId": commit.id,
            "mergeOption": how.name(),
        });
        // Closed before the branch moves, so that it keeps the commits it merged.
        self.pulls.put(&req.ctx.sandbox, &key, &done)?;
        let destination = pr["destination"].as_str().unwrap_or_default();
        self.advance(req, &mut repo, destination, Some(&commit.id))?;
        Ok(json!({ "pullRequest": self.pull_json(req, &done) }))
    }

    fn comment_json(c: &Value) -> Value {
        let mut out = json!({
            "commentId": c["commentId"],
            "creationDate": c["created"],
            "lastModifiedDate": c["modified"],
            "authorArn": c["author"],
            "deleted": c["deleted"],
            "clientRequestToken": c["token"],
        });
        if c["deleted"] != true {
            out["content"] = c["content"].clone();
        }
        if !c["inReplyTo"].is_null() {
            out["inReplyTo"] = c["inReplyTo"].clone();
        }
        out
    }

    fn comment_text(body: &Value) -> R<&str> {
        let c = required(body, "content", "CommentContentRequiredException")?;
        if c.chars().count() > 10240 {
            return Err(fail(
                "CommentContentSizeLimitExceededException",
                "the comment is too long",
            ));
        }
        Ok(c)
    }

    fn save_comment(&self, req: &Req, c: &Value) -> R<()> {
        let key = format!(
            "{}{}",
            req.prefix(),
            c["commentId"].as_str().unwrap_or_default()
        );
        self.comments.put(&req.ctx.sandbox, &key, c)
    }

    fn comment(&self, req: &Req, body: &Value, member: &str) -> R<Value> {
        let id = required(body, member, "CommentIdRequiredException")?;
        let key = format!("{}{id}", req.prefix());
        self.comments.get(&req.ctx.sandbox, &key).ok_or_else(|| {
            fail(
                "CommentDoesNotExistException",
                format!("comment {id} does not exist"),
            )
        })
    }

    /// A new comment record with `thread`'s place in the repository.
    fn new_comment(&self, req: &Req, body: &Value, mut thread: Value) -> R<Value> {
        let content = Self::comment_text(body)?;
        let token = text(body, "clientRequestToken").map(str::to_string);
        if let Some(token) = &token {
            let prior = self
                .comments
                .list(&req.ctx.sandbox, &req.prefix())
                .into_iter()
                .map(|(_, c)| c)
                .find(|c| c["token"] == token.as_str());
            if let Some(prior) = prior {
                let same = prior["content"] == content && prior["inReplyTo"] == thread["inReplyTo"];
                if !same {
                    return Err(fail(
                        "IdempotencyParameterMismatchException",
                        "the token was used for a different comment",
                    ));
                }
                return Ok(prior);
            }
        }
        let now = self.now();
        // Ids sort by when they were made.
        let id = format!("{:020}-{}", (now * 1e6) as u64, self.host.ids.uuid());
        thread["commentId"] = json!(id);
        thread["content"] = json!(content);
        thread["created"] = json!(now);
        thread["modified"] = json!(now);
        thread["author"] = json!(req.caller());
        thread["deleted"] = json!(false);
        thread["token"] = json!(token.unwrap_or_else(|| self.host.ids.uuid().to_string()));
        self.save_comment(req, &thread)?;
        Ok(thread)
    }

    fn thread_of(&self, req: &Req, repo: &Repo, body: &Value) -> R<Value> {
        let after = required(body, "afterCommitId", "CommitIdRequiredException")?;
        let after = self.must_commit(req, repo, after, "CommitDoesNotExistException")?;
        let before = match text(body, "beforeCommitId") {
            Some(id) => Some(self.must_commit(req, repo, id, "CommitDoesNotExistException")?),
            None => None,
        };
        if before.as_ref().is_some_and(|b| b.id == after.id) {
            return Err(fail(
                "BeforeCommitIdAndAfterCommitIdAreSameException",
                "the commits are the same",
            ));
        }
        let mut thread = json!({
            "repositoryId": repo.id,
            "beforeCommitId": before.as_ref().map(|c| c.id.clone()),
            "afterCommitId": after.id,
        });
        let location = &body["location"];
        if !location.is_null() {
            let path = required(location, "filePath", "PathRequiredException")?;
            let side = match text(location, "relativeFileVersion") {
                None | Some("AFTER") => Some(&after),
                Some("BEFORE") => before.as_ref(),
                Some(_) => {
                    return Err(fail(
                        "InvalidRelativeFileVersionEnumException",
                        "Invalid relativeFileVersion",
                    ))
                }
            };
            if !side.is_some_and(|c| c.files.contains_key(path)) {
                return Err(fail("PathDoesNotExistException", format!("no file {path}")));
            }
            thread["location"] = location.clone();
            thread["beforeBlobId"] = json!(before
                .as_ref()
                .and_then(|c| c.files.get(path))
                .map(|e| &e.blob));
            thread["afterBlobId"] = json!(after.files.get(path).map(|e| &e.blob));
        }
        Ok(thread)
    }

    fn thread_json(thread: &Value, comment: Value, repo: &str) -> Value {
        let mut out = json!({ "repositoryName": repo, "comment": comment });
        for m in [
            "pullRequestId",
            "beforeCommitId",
            "afterCommitId",
            "beforeBlobId",
            "afterBlobId",
            "location",
        ] {
            if !thread[m].is_null() {
                out[m] = thread[m].clone();
            }
        }
        out
    }

    pub fn post_comment(&self, req: &Req, body: &Value, on_pull: bool) -> R<Value> {
        let repo = self.repo(req, body)?;
        let pr = if on_pull {
            let (_, pr) = self.pull(req, body)?;
            if pr["repositoryId"] != repo.id.as_str() {
                return Err(fail(
                    "RepositoryNotAssociatedWithPullRequestException",
                    "the pull request is on another repository",
                ));
            }
            required(body, "beforeCommitId", "CommitIdRequiredException")?;
            Some(pr)
        } else {
            None
        };
        let mut thread = self.thread_of(req, &repo, body)?;
        if let Some(pr) = pr {
            thread["pullRequestId"] = pr["id"].clone();
        }
        let c = self.new_comment(req, body, thread)?;
        Ok(Self::thread_json(&c, Self::comment_json(&c), &repo.name))
    }

    pub fn reply(&self, req: &Req, body: &Value) -> R<Value> {
        let parent = self.comment(req, body, "inReplyTo")?;
        let mut thread = json!({ "inReplyTo": parent["commentId"] });
        for m in [
            "repositoryId",
            "pullRequestId",
            "beforeCommitId",
            "afterCommitId",
            "beforeBlobId",
            "afterBlobId",
            "location",
        ] {
            thread[m] = parent[m].clone();
        }
        let c = self.new_comment(req, body, thread)?;
        Ok(json!({ "comment": Self::comment_json(&c) }))
    }

    pub fn change_comment(&self, req: &Req, body: &Value, op: &str) -> R<Value> {
        let mut c = self.comment(req, body, "commentId")?;
        if op != "GetComment" {
            if c["deleted"] == true {
                return Err(fail("CommentDeletedException", "the comment was deleted"));
            }
            if op == "UpdateComment" {
                if c["author"] != req.caller().as_str() {
                    return Err(fail(
                        "CommentNotCreatedByCallerException",
                        "only the author may change a comment",
                    ));
                }
                c["content"] = json!(Self::comment_text(body)?);
            } else {
                c["deleted"] = json!(true);
                c["content"] = json!("");
            }
            c["modified"] = json!(self.now());
            self.save_comment(req, &c)?;
        }
        Ok(json!({ "comment": Self::comment_json(&c) }))
    }

    /// Comment threads on a pull request or between two commits.
    pub fn comments(&self, req: &Req, body: &Value, on_pull: bool) -> R<Value> {
        let (repo, pull) = if on_pull {
            let (_, pr) = self.pull(req, body)?;
            let repo = match text(body, "repositoryName") {
                Some(_) => self.repo(req, body)?,
                None => self
                    .repo_by_id(req, pr["repositoryId"].as_str().unwrap_or_default())
                    .ok_or_else(|| fail("RepositoryDoesNotExistException", "no repository"))?,
            };
            (repo, pr["id"].clone())
        } else {
            required(body, "afterCommitId", "CommitIdRequiredException")?;
            (self.repo(req, body)?, Value::Null)
        };
        let mut threads: Vec<(Value, Vec<Value>)> = Vec::new();
        for (_, c) in self.comments.list(&req.ctx.sandbox, &req.prefix()) {
            let wanted = c["repositoryId"] == repo.id.as_str()
                && c["pullRequestId"] == pull
                && ["beforeCommitId", "afterCommitId"]
                    .iter()
                    .all(|m| body[*m].is_null() || body[*m] == c[*m]);
            if !wanted {
                continue;
            }
            let mut place = Self::thread_json(&c, Value::Null, &repo.name);
            if let Some(o) = place.as_object_mut() {
                o.remove("comment");
            }
            let comment = Self::comment_json(&c);
            match threads.iter_mut().find(|(p, _)| *p == place) {
                Some((_, comments)) => comments.push(comment),
                None => threads.push((place, vec![comment])),
            }
        }
        let data: Vec<Value> = threads
            .into_iter()
            .map(|(mut place, comments)| {
                place["comments"] = json!(comments);
                place
            })
            .collect();
        let (items, next) = page(data, body, "maxResults", 100)?;
        let member = if on_pull {
            "commentsForPullRequestData"
        } else {
            "commentsForComparedCommitData"
        };
        let mut out = json!({});
        out[member] = json!(items);
        Ok(with(out, "nextToken", next))
    }
}
