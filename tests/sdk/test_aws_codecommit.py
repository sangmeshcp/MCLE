# verifies(L2): aws/codecommit: CreateRepository, GetRepository, BatchGetRepositories, ListRepositories, UpdateRepositoryName, UpdateRepositoryDescription, DeleteRepository, UpdateDefaultBranch
# verifies(L2): aws/codecommit: TagResource, UntagResource, ListTagsForResource, CreateBranch, GetBranch, ListBranches, DeleteBranch
# verifies(L2): aws/codecommit: CreateCommit, PutFile, DeleteFile, GetCommit, BatchGetCommits, GetFile, GetBlob, GetFolder, GetDifferences
# verifies(L2): aws/codecommit: GetMergeOptions, GetMergeConflicts, MergeBranchesByFastForward, MergeBranchesBySquash, MergeBranchesByThreeWay
# verifies(L2): aws/codecommit: CreatePullRequest, GetPullRequest, ListPullRequests, UpdatePullRequestTitle, UpdatePullRequestDescription, UpdatePullRequestStatus
# verifies(L2): aws/codecommit: MergePullRequestByFastForward, MergePullRequestBySquash, MergePullRequestByThreeWay
# verifies(L2): aws/codecommit: PostCommentForPullRequest, PostCommentForComparedCommit, PostCommentReply, GetComment, UpdateComment, DeleteCommentContent, GetCommentsForPullRequest, GetCommentsForComparedCommit
# verifies(L2): aws/codecommit: PutRepositoryTriggers, GetRepositoryTriggers, TestRepositoryTriggers
import hashlib
import json
import time

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError


def client(sandbox, name="codecommit"):
    url, sb = sandbox
    return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x",
                        config=Config(retries={"max_attempts": 1}))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def blob_id(data):
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def repository(cc, name="repo"):
    cc.create_repository(repositoryName=name)
    return cc.put_file(repositoryName=name, branchName="main", filePath="README.md",
                       fileContent=b"one\n", name="a", email="a@example.com")["commitId"]


def test_repositories(sandbox):
    cc = client(sandbox)
    meta = cc.create_repository(repositoryName="r1", repositoryDescription="d",
                                tags={"a": "1"})["repositoryMetadata"]
    assert meta["Arn"] == "arn:aws:codecommit:us-east-1:000000000000:r1" and "defaultBranch" not in meta
    cc.create_repository(repositoryName="r2")
    assert code(cc.create_repository, repositoryName="r1") == "RepositoryNameExistsException"
    assert code(cc.create_repository, repositoryName="x.git") == "InvalidRepositoryNameException"
    assert code(cc.create_repository, repositoryName="k", kmsKeyId="key") == "EncryptionKeyInvalidUsageException"
    assert [r["repositoryName"] for r in cc.list_repositories(order="descending")["repositories"]] == ["r2", "r1"]
    got = cc.batch_get_repositories(repositoryNames=["r1", "nope"])
    assert got["repositoriesNotFound"] == ["nope"] and got["repositories"][0]["repositoryDescription"] == "d"
    cc.update_repository_description(repositoryName="r1", repositoryDescription="e")
    cc.update_repository_name(oldName="r1", newName="r3")
    assert code(cc.get_repository, repositoryName="r1") == "RepositoryDoesNotExistException"
    moved = cc.get_repository(repositoryName="r3")["repositoryMetadata"]
    assert moved["repositoryId"] == meta["repositoryId"] and moved["repositoryDescription"] == "e"
    cc.tag_resource(resourceArn=moved["Arn"], tags={"b": "2"})
    cc.untag_resource(resourceArn=moved["Arn"], tagKeys=["a"])
    assert cc.list_tags_for_resource(resourceArn=moved["Arn"])["tags"] == {"b": "2"}
    assert cc.delete_repository(repositoryName="r3")["repositoryId"] == meta["repositoryId"]
    assert "repositoryId" not in cc.delete_repository(repositoryName="r3")


def test_branches_commits_and_files(sandbox):
    cc = client(sandbox)
    cc.create_repository(repositoryName="repo")
    first = cc.put_file(repositoryName="repo", branchName="main", filePath="README.md",
                        fileContent=b"one\n", name="a", email="a@example.com", commitMessage="start")
    assert first["blobId"] == blob_id(b"one\n")
    assert cc.get_repository(repositoryName="repo")["repositoryMetadata"]["defaultBranch"] == "main"
    assert code(cc.put_file, repositoryName="repo", branchName="main", filePath="b",
                fileContent=b"x") == "ParentCommitIdRequiredException"
    assert code(cc.put_file, repositoryName="repo", branchName="main", filePath="README.md",
                fileContent=b"one\n", parentCommitId=first["commitId"]) == "SameFileContentException"
    second = cc.create_commit(repositoryName="repo", branchName="main", parentCommitId=first["commitId"],
                              authorName="b", commitMessage="more",
                              putFiles=[{"filePath": "src/a.py", "fileContent": b"a\n"},
                                        {"filePath": "docs/README.md",
                                         "sourceFile": {"filePath": "README.md", "isMove": True}}])
    assert sorted(f["absolutePath"] for f in second["filesAdded"]) == ["docs/README.md", "src/a.py"]
    assert second["filesDeleted"][0]["absolutePath"] == "README.md"
    assert code(cc.create_commit, repositoryName="repo", branchName="main",
                parentCommitId=first["commitId"]) == "ParentCommitIdOutdatedException"
    assert code(cc.create_commit, repositoryName="repo", branchName="main",
                parentCommitId=second["commitId"]) == "NoChangeException"
    assert code(cc.put_file, repositoryName="repo", branchName="main", filePath="src",
                fileContent=b"x", parentCommitId=second["commitId"]) == "FileNameConflictsWithDirectoryNameException"
    commit = cc.get_commit(repositoryName="repo", commitId=second["commitId"])["commit"]
    assert commit["parents"] == [first["commitId"]] and commit["author"]["name"] == "b"
    assert commit["treeId"] == second["treeId"] and commit["message"] == "more"
    batch = cc.batch_get_commits(repositoryName="repo", commitIds=[first["commitId"], "0" * 40])
    assert len(batch["commits"]) == 1 and batch["errors"][0]["errorCode"] == "CommitIdDoesNotExistException"
    assert cc.get_file(repositoryName="repo", filePath="src/a.py")["fileContent"] == b"a\n"
    old = cc.get_file(repositoryName="repo", filePath="README.md", commitSpecifier=first["commitId"])
    assert old["fileSize"] == 4 and old["fileMode"] == "NORMAL"
    assert cc.get_blob(repositoryName="repo", blobId=first["blobId"])["content"] == b"one\n"
    folder = cc.get_folder(repositoryName="repo", folderPath="/")
    assert [f["relativePath"] for f in folder["subFolders"]] == ["docs", "src"] and folder["files"] == []
    assert folder["treeId"] == second["treeId"]
    assert code(cc.get_folder, repositoryName="repo", folderPath="nope") == "FolderDoesNotExistException"
    diff = cc.get_differences(repositoryName="repo", beforeCommitSpecifier=first["commitId"],
                              afterCommitSpecifier="main")["differences"]
    assert [d["changeType"] for d in diff] == ["D", "A", "A"]
    assert len(cc.get_differences(repositoryName="repo", afterCommitSpecifier="main",
                                  afterPath="src")["differences"]) == 1

    cc.create_branch(repositoryName="repo", branchName="dev", commitId=first["commitId"])
    assert code(cc.create_branch, repositoryName="repo", branchName="dev",
                commitId=first["commitId"]) == "BranchNameExistsException"
    assert cc.list_branches(repositoryName="repo")["branches"] == ["dev", "main"]
    assert cc.get_branch(repositoryName="repo", branchName="dev")["branch"]["commitId"] == first["commitId"]
    assert code(cc.delete_branch, repositoryName="repo", branchName="main") == "DefaultBranchCannotBeDeletedException"
    cc.update_default_branch(repositoryName="repo", defaultBranchName="dev")
    assert cc.delete_branch(repositoryName="repo", branchName="main")["deletedBranch"]["branchName"] == "main"
    gone = cc.delete_file(repositoryName="repo", branchName="dev", filePath="README.md",
                          parentCommitId=first["commitId"])
    assert gone["blobId"] == first["blobId"]
    assert code(cc.get_file, repositoryName="repo", filePath="README.md") == "FileDoesNotExistException"


def test_merges(sandbox):
    cc = client(sandbox)
    base = repository(cc)
    for name in ("ff", "feature", "clash"):
        cc.create_branch(repositoryName="repo", branchName=name, commitId=base)

    def put(branch, path, content):
        head = cc.get_branch(repositoryName="repo", branchName=branch)["branch"]["commitId"]
        return cc.put_file(repositoryName="repo", branchName=branch, filePath=path,
                           fileContent=content, parentCommitId=head)["commitId"]

    tip = put("ff", "ff.txt", b"f")
    specifiers = {"repositoryName": "repo", "destinationCommitSpecifier": "main"}
    assert cc.get_merge_options(sourceCommitSpecifier="ff", **specifiers)["mergeOptions"] \
        == ["FAST_FORWARD_MERGE", "SQUASH_MERGE", "THREE_WAY_MERGE"]
    assert cc.merge_branches_by_fast_forward(sourceCommitSpecifier="ff", **specifiers)["commitId"] == tip
    put("feature", "feature.txt", b"g")
    assert code(cc.merge_branches_by_fast_forward, sourceCommitSpecifier="feature", **specifiers) \
        == "ManualMergeRequiredException"
    merged = cc.merge_branches_by_three_way(sourceCommitSpecifier="feature", **specifiers)["commitId"]
    assert len(cc.get_commit(repositoryName="repo", commitId=merged)["commit"]["parents"]) == 2
    put("clash", "README.md", b"theirs\n")
    put("main", "README.md", b"ours\n")
    found = cc.get_merge_conflicts(sourceCommitSpecifier="clash", mergeOption="THREE_WAY_MERGE", **specifiers)
    assert found["mergeable"] is False and found["conflictMetadataList"][0]["filePath"] == "README.md"
    assert code(cc.merge_branches_by_squash, sourceCommitSpecifier="clash", **specifiers) \
        == "ManualMergeRequiredException"
    squashed = cc.merge_branches_by_squash(sourceCommitSpecifier="clash",
                                           conflictResolutionStrategy="ACCEPT_SOURCE", **specifiers)["commitId"]
    assert len(cc.get_commit(repositoryName="repo", commitId=squashed)["commit"]["parents"]) == 1
    assert cc.get_file(repositoryName="repo", filePath="README.md")["fileContent"] == b"theirs\n"


def test_pull_requests_and_comments(sandbox):
    cc = client(sandbox)
    base = repository(cc)
    cc.create_branch(repositoryName="repo", branchName="topic", commitId=base)
    target = {"repositoryName": "repo", "sourceReference": "topic"}
    pr = cc.create_pull_request(title="t", targets=[target], clientRequestToken="tok")["pullRequest"]
    number = pr["pullRequestId"]
    assert cc.create_pull_request(title="t", targets=[target],
                                  clientRequestToken="tok")["pullRequest"]["pullRequestId"] == number
    assert pr["pullRequestTargets"][0]["destinationReference"] == "refs/heads/main"
    tip = cc.put_file(repositoryName="repo", branchName="topic", filePath="new.txt", fileContent=b"n",
                      parentCommitId=base)["commitId"]
    moved = cc.get_pull_request(pullRequestId=number)["pullRequest"]
    assert moved["pullRequestTargets"][0]["sourceCommit"] == tip and moved["revisionId"] != pr["revisionId"]
    cc.update_pull_request_title(pullRequestId=number, title="u")
    cc.update_pull_request_description(pullRequestId=number, description="d")
    assert cc.list_pull_requests(repositoryName="repo", pullRequestStatus="OPEN")["pullRequestIds"] == [number]

    posted = cc.post_comment_for_pull_request(
        pullRequestId=number, repositoryName="repo", beforeCommitId=base, afterCommitId=tip,
        location={"filePath": "new.txt", "filePosition": 1, "relativeFileVersion": "AFTER"}, content="c")
    first = posted["comment"]["commentId"]
    reply = cc.post_comment_reply(inReplyTo=first, content="r")["comment"]["commentId"]
    threads = cc.get_comments_for_pull_request(pullRequestId=number)["commentsForPullRequestData"]
    assert [c["content"] for c in threads[0]["comments"]] == ["c", "r"]
    cc.update_comment(commentId=reply, content="s")
    assert cc.get_comment(commentId=reply)["comment"]["content"] == "s"
    assert cc.delete_comment_content(commentId=reply)["comment"]["deleted"] is True
    cc.post_comment_for_compared_commit(repositoryName="repo", afterCommitId=tip, content="z")
    data = cc.get_comments_for_compared_commit(repositoryName="repo", afterCommitId=tip)
    assert len(data["commentsForComparedCommitData"]) == 1

    assert code(cc.merge_pull_request_by_fast_forward, pullRequestId=number, repositoryName="repo",
                sourceCommitId=base) == "TipOfSourceReferenceIsDifferentException"
    done = cc.merge_pull_request_by_fast_forward(pullRequestId=number, repositoryName="repo")["pullRequest"]
    assert done["pullRequestStatus"] == "CLOSED"
    assert done["pullRequestTargets"][0]["mergeMetadata"]["isMerged"] is True
    assert cc.get_branch(repositoryName="repo", branchName="main")["branch"]["commitId"] == tip
    assert code(cc.update_pull_request_status, pullRequestId=number,
                pullRequestStatus="OPEN") == "InvalidPullRequestStatusUpdateException"

    def change(branch, path):
        head = cc.get_branch(repositoryName="repo", branchName="main")["branch"]["commitId"]
        cc.create_branch(repositoryName="repo", branchName=branch, commitId=head)
        cc.put_file(repositoryName="repo", branchName=branch, filePath=path, fileContent=b"x",
                    parentCommitId=head)
        return cc.create_pull_request(title=branch, targets=[
            {"repositoryName": "repo", "sourceReference": branch}])["pullRequest"]["pullRequestId"]

    one, two, three = change("s", "s.txt"), change("w", "w.txt"), change("c", "c.txt")
    for call, which in ((cc.merge_pull_request_by_squash, one), (cc.merge_pull_request_by_three_way, two)):
        assert call(pullRequestId=which, repositoryName="repo")["pullRequest"]["pullRequestStatus"] == "CLOSED"
    closed = cc.update_pull_request_status(pullRequestId=three, pullRequestStatus="CLOSED")["pullRequest"]
    assert closed["pullRequestTargets"][0]["mergeMetadata"]["isMerged"] is False


def test_triggers_tell_a_queue_through_a_topic(sandbox):
    cc, sns, sqs = client(sandbox), client(sandbox, "sns"), client(sandbox, "sqs")
    base = repository(cc)
    q = sqs.create_queue(QueueName="pushes")["QueueUrl"]
    topic = sns.create_topic(Name="pushes")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint="arn:aws:sqs:us-east-1:000000000000:pushes",
                  Attributes={"RawMessageDelivery": "true"})
    trigger = {"name": "t", "destinationArn": topic, "events": ["createReference"], "customData": "c"}
    made = cc.put_repository_triggers(repositoryName="repo", triggers=[trigger])["configurationId"]
    got = cc.get_repository_triggers(repositoryName="repo")
    assert got["configurationId"] == made and got["triggers"][0]["name"] == "t"

    def receive():
        deadline = time.time() + 10
        while True:
            for m in sqs.receive_message(QueueUrl=q).get("Messages", []):
                sqs.delete_message(QueueUrl=q, ReceiptHandle=m["ReceiptHandle"])
                return json.loads(m["Body"])["Records"][0]
            assert time.time() < deadline

    cc.create_branch(repositoryName="repo", branchName="dev", commitId=base)
    record = receive()
    assert record["codecommit"]["references"] == [{"commit": base, "ref": "refs/heads/dev", "created": True}]
    assert record["eventTriggerName"] == "t" and record["customData"] == "c"
    assert cc.test_repository_triggers(repositoryName="repo", triggers=[trigger])["successfulExecutions"] == ["t"]
    receive()
    bad = dict(trigger, destinationArn="arn:aws:sns:us-east-1:000000000000:none")
    assert cc.test_repository_triggers(repositoryName="repo", triggers=[bad])["failedExecutions"][0]["trigger"] == "t"
    assert code(cc.put_repository_triggers, repositoryName="repo",
                triggers=[dict(trigger, destinationArn="arn:aws:sqs:us-east-1:000000000000:pushes")]) \
        == "InvalidRepositoryTriggerDestinationArnException"
