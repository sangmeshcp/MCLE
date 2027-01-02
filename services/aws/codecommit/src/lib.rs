#![forbid(unsafe_code)]

//! CodeCommit through its API: repositories, branches, commits, files, pull requests, comments
//! and triggers. There is no git protocol.

mod common;
mod files;
#[path = "../gen/mod.rs"]
pub mod gen;
mod git;
mod merge;
mod pulls;
mod repo;
mod triggers;

use common::{Req, Stores};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use merge::MergeKind;
use serde_json::Value;
use std::sync::Arc;

pub struct CodeCommit {
    stores: Stores,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CodeCommit {
        stores: Stores::new(host),
        lock: Default::default(),
    })
}

impl CodeCommit {
    fn run(&self, req: &Req, op: &str, body: &Value) -> Result<Value, CloudError> {
        let s = &self.stores;
        match op {
            "CreateRepository" => s.create_repository(req, body),
            "GetRepository" => s.get_repository(req, body),
            "BatchGetRepositories" => s.batch_get_repositories(req, body),
            "ListRepositories" => s.list_repositories(req, body),
            "UpdateRepositoryName" => s.update_repository_name(req, body),
            "UpdateRepositoryDescription" => s.update_repository_description(req, body),
            "UpdateDefaultBranch" => s.update_default_branch(req, body),
            "DeleteRepository" => s.delete_repository(req, body),
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                s.tag_resource(req, body, op)
            }
            "CreateBranch" => s.create_branch(req, body),
            "GetBranch" => s.get_branch(req, body),
            "ListBranches" => s.list_branches(req, body),
            "DeleteBranch" => s.delete_branch(req, body),
            "CreateCommit" => s.create_commit(req, body),
            "PutFile" => s.put_file(req, body),
            "DeleteFile" => s.delete_file(req, body),
            "GetCommit" => s.get_commit(req, body),
            "BatchGetCommits" => s.batch_get_commits(req, body),
            "GetFile" => s.get_file(req, body),
            "GetBlob" => s.get_blob(req, body),
            "GetFolder" => s.get_folder(req, body),
            "GetDifferences" => s.get_differences(req, body),
            "GetMergeOptions" => s.merge_options(req, body),
            "GetMergeConflicts" => s.merge_conflicts(req, body),
            "MergeBranchesByFastForward" | "MergeBranchesBySquash" | "MergeBranchesByThreeWay" => {
                s.merge_branches(req, body, MergeKind::of_op(op))
            }
            "CreatePullRequest" => s.create_pull_request(req, body),
            "GetPullRequest" => s.get_pull_request(req, body),
            "ListPullRequests" => s.list_pull_requests(req, body),
            "UpdatePullRequestTitle"
            | "UpdatePullRequestDescription"
            | "UpdatePullRequestStatus" => s.update_pull_request(req, body, op),
            "MergePullRequestByFastForward"
            | "MergePullRequestBySquash"
            | "MergePullRequestByThreeWay" => s.merge_pull_request(req, body, MergeKind::of_op(op)),
            "PostCommentForPullRequest" => s.post_comment(req, body, true),
            "PostCommentForComparedCommit" => s.post_comment(req, body, false),
            "PostCommentReply" => s.reply(req, body),
            "GetComment" | "UpdateComment" | "DeleteCommentContent" => {
                s.change_comment(req, body, op)
            }
            "GetCommentsForPullRequest" => s.comments(req, body, true),
            "GetCommentsForComparedCommit" => s.comments(req, body, false),
            "GetRepositoryTriggers" => s.get_triggers(req, body),
            "PutRepositoryTriggers" => s.put_triggers(req, body),
            _ => Err(CloudError::not_implemented(&req.ctx.service, &req.ctx.op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodeCommit {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }

    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }

    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let req = Req::new(ctx);
        let (out, owed) = {
            let _held = self.lock.lock().await;
            let out = if meta.name == "TestRepositoryTriggers" {
                self.stores.test_triggers(&req, &input.body).await
            } else {
                self.run(&req, meta.name, &input.body)
            };
            let mut owed = self.stores.owed.lock().unwrap_or_else(|p| p.into_inner());
            (out, std::mem::take(&mut *owed))
        };
        // Outside the lock: a function told of a push may read the repository.
        for delivery in owed {
            // CodeCommit drops a notification its destination refuses.
            let _ = self.stores.send(delivery).await;
        }
        out.map(OpOutput::json)
    }
}
