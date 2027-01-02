# verifies(L2): aws/swf: RegisterDomain, DescribeDomain, ListDomains, DeprecateDomain, UndeprecateDomain
# verifies(L2): aws/swf: RegisterWorkflowType, DescribeWorkflowType, ListWorkflowTypes, DeprecateWorkflowType, UndeprecateWorkflowType, DeleteWorkflowType
# verifies(L2): aws/swf: RegisterActivityType, DescribeActivityType, ListActivityTypes, DeprecateActivityType, UndeprecateActivityType, DeleteActivityType
# verifies(L2): aws/swf: StartWorkflowExecution, SignalWorkflowExecution, RequestCancelWorkflowExecution, TerminateWorkflowExecution
# verifies(L2): aws/swf: DescribeWorkflowExecution, GetWorkflowExecutionHistory, ListOpenWorkflowExecutions, ListClosedWorkflowExecutions
# verifies(L2): aws/swf: CountOpenWorkflowExecutions, CountClosedWorkflowExecutions, CountPendingDecisionTasks, CountPendingActivityTasks
# verifies(L2): aws/swf: PollForDecisionTask, PollForActivityTask, RespondDecisionTaskCompleted
# verifies(L2): aws/swf: RespondActivityTaskCompleted, RespondActivityTaskFailed, RespondActivityTaskCanceled, RecordActivityTaskHeartbeat
# verifies(L2): aws/swf: TagResource, UntagResource, ListTagsForResource
import datetime
import json
import urllib.request

import boto3
import pytest
from botocore.config import Config
from botocore.exceptions import ClientError

from conftest import start as start_server

D = "orders"
LIST = {"name": "main"}
WF = {"name": "order", "version": "1"}
ACT = {"name": "charge", "version": "1"}


def client(sandbox):
    url, sb = sandbox
    return boto3.client("swf", endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"],
                        aws_secret_access_key="x", config=Config(retries={"max_attempts": 1}, read_timeout=70))


def advance(url, seconds):
    urllib.request.urlopen(urllib.request.Request(
        f"{url}/_mcle/clock/advance", method="POST", data=json.dumps({"ms": int(seconds * 1000)}).encode()))


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def setup(c):
    c.register_domain(name=D, workflowExecutionRetentionPeriodInDays="30")
    c.register_workflow_type(domain=D, name="order", version="1", defaultTaskList=LIST,
                             defaultExecutionStartToCloseTimeout="3600", defaultTaskStartToCloseTimeout="30",
                             defaultChildPolicy="TERMINATE")
    c.register_activity_type(domain=D, name="charge", version="1", defaultTaskList={"name": "workers"},
                             defaultTaskScheduleToStartTimeout="300", defaultTaskScheduleToCloseTimeout="600",
                             defaultTaskStartToCloseTimeout="120", defaultTaskHeartbeatTimeout="60")
    return c


@pytest.fixture
def swf(sandbox):
    return setup(client(sandbox))


@pytest.fixture
def frozen():
    yield from start_server({"MCLE_CLOCK": "fixed:2030-01-01T00:00:00Z"})


def start(swf, workflow_id="w1", **extra):
    return swf.start_workflow_execution(domain=D, workflowId=workflow_id, workflowType=WF, **extra)["runId"]


def decider(swf, task_list=LIST, **extra):
    task = swf.poll_for_decision_task(domain=D, taskList=task_list, identity="d", **extra)
    assert task["taskToken"], "no decision task"
    return task


def decide(swf, task, *decisions, **extra):
    swf.respond_decision_task_completed(taskToken=task["taskToken"], decisions=list(decisions), **extra)


def decision(kind, **attributes):
    return {"decisionType": kind, kind[0].lower() + kind[1:] + "DecisionAttributes": attributes}


def schedule(activity_id="a1", **extra):
    return decision("ScheduleActivityTask", activityType=ACT, activityId=activity_id, **extra)


def history(swf, workflow_id, run_id, **kwargs):
    return swf.get_workflow_execution_history(
        domain=D, execution={"workflowId": workflow_id, "runId": run_id}, **kwargs)["events"]


def types(events):
    return [e["eventType"] for e in events]


def worker(swf):
    task = swf.poll_for_activity_task(domain=D, taskList={"name": "workers"}, identity="w")
    assert task["taskToken"], "no activity task"
    return task


def recent():
    return {"oldestDate": datetime.datetime(2000, 1, 1)}


def test_domains_types_and_tags(sandbox):
    swf = client(sandbox)
    swf.register_domain(name=D, workflowExecutionRetentionPeriodInDays="1", description="x",
                        tags=[{"key": "a", "value": "1"}])
    assert code(swf.register_domain, name=D, workflowExecutionRetentionPeriodInDays="1") == "DomainAlreadyExistsFault"
    d = swf.describe_domain(name=D)
    assert d["domainInfo"]["status"] == "REGISTERED" and d["configuration"]["workflowExecutionRetentionPeriodInDays"] == "1"
    arn = d["domainInfo"]["arn"]
    assert arn == "arn:aws:swf:us-east-1:000000000000:/domain/orders"
    swf.tag_resource(resourceArn=arn, tags=[{"key": "b", "value": "2"}])
    swf.untag_resource(resourceArn=arn, tagKeys=["a"])
    assert swf.list_tags_for_resource(resourceArn=arn)["tags"] == [{"key": "b", "value": "2"}]
    swf.register_domain(name="other", workflowExecutionRetentionPeriodInDays="NONE")
    first = swf.list_domains(registrationStatus="REGISTERED", maximumPageSize=1)
    second = swf.list_domains(registrationStatus="REGISTERED", maximumPageSize=1, nextPageToken=first["nextPageToken"])
    assert [x["name"] for x in first["domainInfos"] + second["domainInfos"]] == ["orders", "other"]
    swf.deprecate_domain(name="other")
    assert code(swf.deprecate_domain, name="other") == "DomainDeprecatedFault"
    assert [x["name"] for x in swf.list_domains(registrationStatus="DEPRECATED")["domainInfos"]] == ["other"]
    assert code(swf.register_workflow_type, domain="other", name="n", version="1") == "DomainDeprecatedFault"
    swf.undeprecate_domain(name="other")
    assert code(swf.describe_domain, name="none") == "UnknownResourceFault"

    for kind, register, describe, listing, deprecate, undeprecate, delete in [
        ("workflowType", swf.register_workflow_type, swf.describe_workflow_type, swf.list_workflow_types,
         swf.deprecate_workflow_type, swf.undeprecate_workflow_type, swf.delete_workflow_type),
        ("activityType", swf.register_activity_type, swf.describe_activity_type, swf.list_activity_types,
         swf.deprecate_activity_type, swf.undeprecate_activity_type, swf.delete_activity_type),
    ]:
        register(domain=D, name="t", version="1", defaultTaskList=LIST, defaultTaskStartToCloseTimeout="5")
        assert code(register, domain=D, name="t", version="1") == "TypeAlreadyExistsFault"
        named = {kind: {"name": "t", "version": "1"}}
        d = describe(domain=D, **named)
        assert d["typeInfo"]["status"] == "REGISTERED" and d["configuration"]["defaultTaskList"] == LIST
        assert len(listing(domain=D, registrationStatus="REGISTERED")["typeInfos"]) == 1
        assert code(delete, domain=D, **named) == "TypeNotDeprecatedFault"
        deprecate(domain=D, **named)
        assert code(deprecate, domain=D, **named) == "TypeDeprecatedFault"
        assert "deprecationDate" in describe(domain=D, **named)["typeInfo"]
        undeprecate(domain=D, **named)
        deprecate(domain=D, **named)
        delete(domain=D, **named)
        assert code(describe, domain=D, **named) == "UnknownResourceFault"


def test_a_workflow_runs_an_activity(swf):
    run = start(swf, input="in", tagList=["x"])
    assert code(swf.start_workflow_execution, domain=D, workflowId="w1", workflowType=WF) \
        == "WorkflowExecutionAlreadyStartedFault"
    assert swf.count_pending_decision_tasks(domain=D, taskList=LIST)["count"] == 1
    task = decider(swf)
    assert types(task["events"]) == ["WorkflowExecutionStarted", "DecisionTaskScheduled", "DecisionTaskStarted"]
    assert task["events"][0]["workflowExecutionStartedEventAttributes"]["input"] == "in"
    assert task["startedEventId"] == 3 and task["previousStartedEventId"] == 0
    decide(swf, task, schedule(input="42"), executionContext="ctx")
    assert swf.count_pending_activity_tasks(domain=D, taskList={"name": "workers"})["count"] == 1
    work = worker(swf)
    assert work["input"] == "42" and work["activityId"] == "a1" and work["activityType"] == ACT
    assert swf.record_activity_task_heartbeat(taskToken=work["taskToken"], details="half")["cancelRequested"] is False
    d = swf.describe_workflow_execution(domain=D, execution={"workflowId": "w1", "runId": run})
    assert d["openCounts"]["openActivityTasks"] == 1 and d["latestExecutionContext"] == "ctx"
    assert d["executionInfo"]["executionStatus"] == "OPEN" and d["executionInfo"]["tagList"] == ["x"]
    swf.respond_activity_task_completed(taskToken=work["taskToken"], result="done")
    assert code(swf.respond_activity_task_completed, taskToken=work["taskToken"]) == "UnknownResourceFault"
    task = decider(swf)
    assert task["previousStartedEventId"] == 3
    completed = [e for e in task["events"] if e["eventType"] == "ActivityTaskCompleted"][0]
    assert completed["activityTaskCompletedEventAttributes"]["result"] == "done"
    assert swf.count_open_workflow_executions(domain=D, startTimeFilter=recent())["count"] == 1
    assert swf.list_open_workflow_executions(domain=D, startTimeFilter=recent(), typeFilter={"name": "order"}
                                             )["executionInfos"][0]["execution"]["runId"] == run
    decide(swf, task, decision("CompleteWorkflowExecution", result="ok"))
    events = history(swf, "w1", run)
    assert events[-1]["eventType"] == "WorkflowExecutionCompleted"
    assert history(swf, "w1", run, reverseOrder=True)[0] == events[-1]
    page = swf.get_workflow_execution_history(domain=D, execution={"workflowId": "w1", "runId": run},
                                              maximumPageSize=4)
    rest = swf.get_workflow_execution_history(domain=D, execution={"workflowId": "w1", "runId": run},
                                              nextPageToken=page["nextPageToken"])
    assert page["events"] + rest["events"] == events
    closed = swf.list_closed_workflow_executions(domain=D, closeTimeFilter=recent(),
                                                 closeStatusFilter={"status": "COMPLETED"})
    assert closed["executionInfos"][0]["closeStatus"] == "COMPLETED"
    assert swf.count_closed_workflow_executions(domain=D, startTimeFilter=recent())["count"] == 1
    assert swf.count_open_workflow_executions(domain=D, startTimeFilter=recent())["count"] == 0


def test_history_pages_of_a_decision_task(swf):
    start(swf)
    first = decider(swf, maximumPageSize=2)
    assert len(first["events"]) == 2
    second = swf.poll_for_decision_task(domain=D, taskList=LIST, nextPageToken=first["nextPageToken"])
    assert types(second["events"]) == ["DecisionTaskStarted"] and second["taskToken"] == first["taskToken"]


def test_failed_and_cancelled_activities(swf):
    run = start(swf)
    decide(swf, decider(swf), schedule("fail"), schedule("cancel"), schedule("fail"),
           decision("ScheduleActivityTask", activityType={"name": "no", "version": "1"}, activityId="n"))
    first = worker(swf)
    second = worker(swf)
    swf.respond_activity_task_failed(taskToken=first["taskToken"], reason="bad", details="d")
    task = decider(swf)
    causes = [e["scheduleActivityTaskFailedEventAttributes"]["cause"] for e in task["events"]
              if e["eventType"] == "ScheduleActivityTaskFailed"]
    assert causes == ["ACTIVITY_ID_ALREADY_IN_USE", "ACTIVITY_TYPE_DOES_NOT_EXIST"]
    decide(swf, task, decision("RequestCancelActivityTask", activityId="cancel"),
           decision("RequestCancelActivityTask", activityId="nothing"))
    assert swf.record_activity_task_heartbeat(taskToken=second["taskToken"])["cancelRequested"] is True
    swf.respond_activity_task_canceled(taskToken=second["taskToken"], details="stopped")
    seen = types(history(swf, "w1", run))
    for kind in ["ActivityTaskFailed", "ActivityTaskCancelRequested", "RequestCancelActivityTaskFailed",
                 "ActivityTaskCanceled"]:
        assert kind in seen


def test_signals_during_a_decision_and_unhandled_decision(swf):
    run = start(swf)
    task = decider(swf)
    swf.signal_workflow_execution(domain=D, workflowId="w1", signalName="go", input="now")
    decide(swf, task, decision("CompleteWorkflowExecution"))
    events = history(swf, "w1", run)
    assert "CompleteWorkflowExecutionFailed" in types(events)
    assert types(events)[-1] == "DecisionTaskScheduled"
    decide(swf, decider(swf), decision("FailWorkflowExecution", reason="r"))
    assert history(swf, "w1", run)[-1]["workflowExecutionFailedEventAttributes"]["reason"] == "r"
    assert code(swf.signal_workflow_execution, domain=D, workflowId="w1", signalName="go") == "UnknownResourceFault"


def test_timers_and_timeouts_follow_the_clock(frozen):
    url = frozen
    swf = setup(client((url, {"access_key": "test"})))
    run = start(swf)
    decide(swf, decider(swf), decision("StartTimer", timerId="t", startToFireTimeout="100"),
           decision("StartTimer", timerId="u", startToFireTimeout="900"), schedule("slow"))
    worker(swf)
    advance(url, 101)
    events = history(swf, "w1", run)
    # The heartbeat timeout at 60 s comes before the timer at 100 s.
    timed = [e for e in events if e["eventType"] in ("ActivityTaskTimedOut", "TimerFired")]
    assert types(timed) == ["ActivityTaskTimedOut", "TimerFired"]
    assert timed[0]["activityTaskTimedOutEventAttributes"]["timeoutType"] == "HEARTBEAT"
    assert (timed[1]["eventTimestamp"] - timed[0]["eventTimestamp"]).total_seconds() == 40
    task = decider(swf)
    decide(swf, task, decision("CancelTimer", timerId="u"), schedule("unclaimed"))
    advance(url, 301)
    last = [e for e in history(swf, "w1", run) if e["eventType"] == "ActivityTaskTimedOut"][-1]
    assert last["activityTaskTimedOutEventAttributes"]["timeoutType"] == "SCHEDULE_TO_START"
    decider(swf)
    advance(url, 31)
    assert "DecisionTaskTimedOut" in types(history(swf, "w1", run))
    advance(url, 4000)
    assert history(swf, "w1", run)[-1]["eventType"] == "WorkflowExecutionTimedOut"


def test_cancel_terminate_and_continue_as_new(swf):
    run = start(swf)
    swf.request_cancel_workflow_execution(domain=D, workflowId="w1")
    task = decider(swf)
    assert "WorkflowExecutionCancelRequested" in types(task["events"])
    decide(swf, task, decision("ContinueAsNewWorkflowExecution", input="again"))
    new = history(swf, "w1", run)[-1]["workflowExecutionContinuedAsNewEventAttributes"]["newExecutionRunId"]
    task = decider(swf)
    assert task["workflowExecution"]["runId"] == new
    assert task["events"][0]["workflowExecutionStartedEventAttributes"]["continuedExecutionRunId"] == run
    decide(swf, task, decision("CancelWorkflowExecution", details="asked"))
    assert history(swf, "w1", new)[-1]["eventType"] == "WorkflowExecutionCanceled"
    third = start(swf)
    swf.terminate_workflow_execution(domain=D, workflowId="w1", reason="stop")
    assert history(swf, "w1", third)[-1]["workflowExecutionTerminatedEventAttributes"]["cause"] == "OPERATOR_INITIATED"


def test_child_workflows_and_external_signals(swf):
    parent = start(swf, "parent")
    start(swf, "peer", taskList={"name": "peers"})
    decide(swf, decider(swf),
           decision("StartChildWorkflowExecution", workflowType=WF, workflowId="child", taskList={"name": "kids"}),
           decision("SignalExternalWorkflowExecution", workflowId="peer", signalName="hello"),
           decision("SignalExternalWorkflowExecution", workflowId="nobody", signalName="hello"),
           decision("RecordMarker", markerName="m", details="d"))
    seen = types(history(swf, "parent", parent))
    for kind in ["ChildWorkflowExecutionStarted", "ExternalWorkflowExecutionSignaled",
                 "SignalExternalWorkflowExecutionFailed", "MarkerRecorded"]:
        assert kind in seen
    peer = decider(swf, {"name": "peers"})
    assert "WorkflowExecutionSignaled" in types(peer["events"])
    decide(swf, peer, decision("RequestCancelExternalWorkflowExecution", workflowId="parent"))
    decide(swf, decider(swf, {"name": "kids"}), decision("CompleteWorkflowExecution", result="kid"))
    task = decider(swf)
    done = [e for e in task["events"] if e["eventType"] == "ChildWorkflowExecutionCompleted"][0]
    assert done["childWorkflowExecutionCompletedEventAttributes"]["result"] == "kid"
    assert "WorkflowExecutionCancelRequested" in types(task["events"])
    decide(swf, task, decision("StartChildWorkflowExecution", workflowType=WF, workflowId="child2",
                               taskList={"name": "kids"}))
    kid = decider(swf, {"name": "kids"})["workflowExecution"]
    swf.terminate_workflow_execution(domain=D, workflowId="parent")
    assert history(swf, "child2", kid["runId"])[-1]["eventType"] == "WorkflowExecutionTerminated"


def test_refusals(swf):
    start(swf)
    task = decider(swf)
    lambda_task = decision("ScheduleLambdaFunction", id="1", name="f")
    assert code(swf.respond_decision_task_completed, taskToken=task["taskToken"],
                decisions=[lambda_task]) == "OperationNotPermittedFault"
    assert code(swf.respond_decision_task_completed, taskToken=task["taskToken"],
                decisions=[decision("CompleteWorkflowExecution"), schedule()]) == "ValidationException"
    swf.register_workflow_type(domain=D, name="bare", version="1")
    assert code(swf.start_workflow_execution, domain=D, workflowId="b",
                workflowType={"name": "bare", "version": "1"}) == "DefaultUndefinedFault"
    assert code(swf.start_workflow_execution, domain=D, workflowId="b",
                workflowType={"name": "nope", "version": "1"}) == "UnknownResourceFault"
    assert code(swf.list_open_workflow_executions, domain=D, startTimeFilter=recent(),
                tagFilter={"tag": "a"}, executionFilter={"workflowId": "a"}) == "ValidationException"
    assert swf.poll_for_activity_task(domain=D, taskList={"name": "empty"}).get("taskToken", "") == ""
