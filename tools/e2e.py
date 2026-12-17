#!/usr/bin/env python3
"""Exercise the REST API on a fork of Kreivo, with a disposable PostgreSQL.

Run after building the api and its `soft_passkey` example, with a snapshot of
Kreivo (see CONTRIBUTING.md). A release build (`--binaries target/release`) runs
the fork much faster. PostgreSQL binaries (`initdb`, `pg_ctl`, `psql`) are
required; no Docker or real tokens are used.
"""

import argparse
from contextlib import ExitStack
from datetime import date, timedelta
import http.cookiejar
import importlib.util
import json
import os
from pathlib import Path
import secrets
import select
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

from test_postgres import available_port, temporary_postgres


ROOT = Path(__file__).resolve().parents[1]
ORIGINS = ("http://localhost:8088", "http://localhost:5173")
# The page that passkeys belong to: the API is started with it, and the
# software passkey answers as that page's browser.
PASSKEY_ORIGIN = ORIGINS[0]
PASSKEY_HOST = urllib.parse.urlsplit(PASSKEY_ORIGIN).hostname
# A request that waits for a transaction of an account's device (a
# registration, a login, a passkey added or removed) may take longer than the
# others on a slow machine.
DEVICE_SECONDS = 60


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Answer a redirect as it is, as a browser's next stop."""

    def redirect_request(self, *_):
        return None


# The test euro the fork pays in, and the minimum of it every account keeps.
PAYMENT_ASSET = {"asset": {"here": 1}, "minimum": "10", "symbol": "tEUR", "decimals": 2}
MINIMUM = 10


def held(available):
    """What an account holds, given what it may spend: the asset's minimum
    stays in any account that holds some."""
    return available + MINIMUM * (available > 0)


class Client:
    secret_markers = ()

    def __init__(self, base, origin=ORIGINS[0]):
        self.base = base
        self.origin = origin
        self.cookies = http.cookiejar.CookieJar()
        self.opener = urllib.request.build_opener(
            urllib.request.ProxyHandler({}),
            urllib.request.HTTPCookieProcessor(self.cookies),
        )
        self.session = None
        self.username = None

    def request(self, method, path, body=None, expected=200, headers=None, timeout=10):
        fields = {"Origin": self.origin}
        if self.session:
            fields["X-CSRF-Token"] = self.session["csrfToken"]
        if body is not None:
            fields["Content-Type"] = "application/json"
        fields.update(headers or {})
        request = urllib.request.Request(
            self.base + path,
            data=None if body is None else json.dumps(body).encode(),
            headers=fields,
            method=method,
        )
        try:
            response = self.opener.open(request, timeout=timeout)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            raw = response.read()
            for name, marker in self.secret_markers:
                require(marker not in raw, f"{method} {path} disclosed {name}")
            try:
                value = json.loads(raw) if raw else None
            except json.JSONDecodeError:
                value = None
            # Do not include request bodies, cookies, or server error text.
            code = value.get("code", "unknown") if isinstance(value, dict) else "non-json"
            allowed = (expected,) if isinstance(expected, int) else expected
            require(response.status in allowed,
                    f"{method} {path}: expected {expected}, got {response.status} ({code})")
            return value

    def authenticate(self, path, body):
        self.username = body.get("username")
        self.session = self.request("POST", path, body, 201 if path.endswith("/register") else 200,
                                    timeout=DEVICE_SECONDS)
        return self.session["accountId"]

    def command(self, method, path, body=None, operation_id=None, expected_outcome="Success", expected_status="Finalized"):
        key = operation_id or "0x" + secrets.token_hex(16)
        reference = self.request(method, path, body, 202, {"Idempotency-Key": key})
        require(reference["operationId"] == key, "adapter changed caller idempotency key")
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            operation = self.request("GET", "/api/operations/" + key)
            if operation["status"] == expected_status:
                if expected_status != "Finalized":
                    require(operation["receipt"] is None, "adapter admission fabricated a provider receipt")
                    return operation
                require((operation.get("receipt") is None) != (operation.get("taskResult") is None),
                        "finality must have exactly one real result source")
                receipt = operation.get("receipt") or operation.get("taskResult")
                require(expected_outcome is None or receipt["outcome"]["type"] == expected_outcome,
                        f"expected {expected_outcome}, got {receipt['outcome'].get('type')}: "
                        f"{receipt['outcome'].get('code')}")
                return operation
            require(operation["status"] not in ("Rejected", "Expired"),
                    f"operation terminated: {operation.get('errorCode')}")
            time.sleep(0.1)
        raise AssertionError(f"operation did not finalize: {key}")

    def top_up(self, amount, action="pay", method="card"):
        """Top up this account at the fake payment provider: open a checkout,
        then pay or decline there, as the browser would, and read the top-up."""
        return_url = self.origin + "/fund"
        created = self.request("POST", "/api/top-ups", {
            "amount": str(amount), "method": method, "returnUrl": return_url,
        }, 201, {"Idempotency-Key": "0x" + secrets.token_hex(16)})
        require(created["status"] == "awaiting_payment", "a new top-up is not awaiting payment")
        checkout = self.base + urllib.parse.urlsplit(created["checkoutUrl"]).path
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect)
        form = urllib.request.Request(checkout, data=("action=" + action).encode(), method="POST", headers={
            "Origin": self.origin, "Content-Type": "application/x-www-form-urlencoded"})
        try:
            opener.open(form, timeout=DEVICE_SECONDS).close()
            raise AssertionError("the checkout did not send the browser back")
        except urllib.error.HTTPError as answer:
            require(answer.code == 303
                    and answer.headers["Location"] == return_url + "?topUpId=" + created["topUpId"],
                    "the checkout sent the browser elsewhere")
        return self.request("GET", "/api/top-ups/" + created["topUpId"])

    def first_sse_after(self, cursor):
        request = urllib.request.Request(
            self.base + "/api/events",
            headers={"Origin": self.origin, "Last-Event-ID": str(cursor)},
        )
        with self.opener.open(request, timeout=10) as response:
            require("text/event-stream" in response.headers.get("Content-Type", ""),
                    "events endpoint did not return SSE")
            event_id = None
            data = []
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                line = response.readline().decode().rstrip("\r\n")
                for name, marker in self.secret_markers:
                    require(marker not in line.encode(), f"SSE disclosed {name}")
                if line.startswith("id:"):
                    event_id = int(line[3:].strip())
                elif line.startswith("data:"):
                    data.append(line[5:].strip())
                elif not line and data:
                    value = json.loads("\n".join(data))
                    require(event_id == value["notificationId"] and event_id > cursor,
                            "SSE did not resume after the authorized cursor")
                    return value
            raise AssertionError("SSE did not emit a persisted notification")


def stop_process(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)


class SoftPasskey:
    """A passkey in software: the `soft_passkey` example of the api, which holds it while it runs."""

    def __init__(self, stack, binaries):
        helper = binaries / "examples/soft_passkey"
        require(helper.is_file(), f"{helper} is missing: `cargo test -p api --no-run`, with the "
                "profile of the api, builds it (see CONTRIBUTING.md)")
        # It writes nothing of a request to its standard error.
        self.process = subprocess.Popen([str(helper)], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE)
        stack.callback(stop_process, self.process)

    def answer(self, ceremony, options):
        """What the passkey answers to the options of a `create` or of a `get`."""
        request = {"origin": PASSKEY_ORIGIN, ceremony: options}
        self.process.stdin.write(json.dumps(request).encode() + b"\n")
        self.process.stdin.flush()
        ready, _, _ = select.select([self.process.stdout], [], [], 30)
        require(ready, f"the software passkey did not answer the {ceremony} options")
        line = self.process.stdout.readline()
        require(line.endswith(b"\n"), "the software passkey exited")
        answer = json.loads(line)
        # Its answer and its error text stay out of the output, as request bodies do.
        require("error" not in answer, f"the software passkey refused the {ceremony} options")
        return answer


def exercise_project_brief(client, coordinator, worker, outsider, project_path):
    """Descriptive adapter writes must not change signed provider state or funds."""
    path = project_path + "/brief"
    project = client.request("GET", project_path)
    balances = [actor.request("GET", "/api/balance") for actor in (client, coordinator, worker)]
    require(client.request("GET", path) is None, "new project already has a brief")
    outsider.request("GET", path, expected=404)
    worker.request("GET", path, expected=404)
    doc = json.loads((ROOT / "api/openapi.json").read_text())
    brief = doc["components"]["schemas"]["ProjectBrief"]["examples"][0]
    brief["projectType"] = "Full Stack"
    body = {"expectedRevision": 0, "brief": brief}
    coordinator.request("PUT", path, body, 403)
    outsider.request("PUT", path, body, 404)
    client.request("PUT", path, body, 403, {"X-CSRF-Token": "forged"})
    saved = client.request("PUT", path, body, 201)
    require(saved["revision"] == 1 and saved["brief"] == brief, "brief lost its fields or order")
    require(client.request("PUT", path, body) == saved, "exact initial retry changed revision")
    require(coordinator.request("GET", path) == saved, "coordinator cannot read the project brief")
    body = {"expectedRevision": 1, "brief": {**brief, "summary": "Updated project summary"}}
    updated = client.request("PUT", path, body)
    require(updated["revision"] == 2, "brief update did not increment once")
    require(client.request("PUT", path, body) == updated, "exact update retry changed revision")
    stale = client.request("PUT", path, {**body, "brief": brief}, 409)
    require(stale["code"] == "brief_revision_conflict", "stale edit overwrote the brief")
    require(client.request("GET", project_path) == project, "brief write changed provider project state")
    require([actor.request("GET", "/api/balance") for actor in (client, coordinator, worker)] == balances,
            "descriptive budget changed available funds")


def notified(actor):
    """Every event the actor has been notified of, oldest first."""
    events, cursor = [], 0
    while True:
        page = actor.request("GET", f"/api/notifications?after={cursor}")
        events += [item["event"] for item in page["notifications"]]
        if not page["notifications"] or page["nextCursor"] == cursor:
            return events
        cursor = page["nextCursor"]


def prepare_single(base, admin_password, milestones=1):
    admin = Client(base)
    admin.authenticate("/api/auth/login", {"username": "admin", "password": admin_password})
    require(admin.session["isAdmin"], "bootstrap administrator missing")
    people = {}
    password = secrets.token_urlsafe(24)
    for name in ("client", "coordinator", "worker", "outsider"):
        actor = Client(base, ORIGINS[len(people) % 2])
        actor.authenticate("/api/auth/register", {
            "username": name + secrets.token_hex(4), "password": password, "displayName": name,
        })
        require(not actor.session["isAdmin"], "registration granted administrative authority")
        people[name] = actor
    client, coordinator, worker, outsider = (people[name] for name in people)
    catalog = client.request("GET", "/api/catalog")
    require(len(catalog["roles"]) == 9 and len(catalog["skills"]) == 33, "legacy catalog seed differs")
    require(any(role["id"] == 1 and role["fixed"] for role in catalog["roles"]), "coordinator role not fixed")
    for actor in (coordinator, worker):
        actor.command("POST", "/api/workers", {
            "displayName": actor.session["displayName"],
            "qualifications": {"roleIds": [3], "skillIds": [1, 5, 13]},
            "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
        })
    coordinator_account, worker_account = (actor.session["accountId"] for actor in (coordinator, worker))
    admin.command("POST", "/api/admin/coordinators", {"account": coordinator_account})
    coordinator.command("PUT", "/api/workers/me/mode", {"mode": "Coordinator"})
    funded = client.top_up(10000)
    require(funded["status"] == "delivered", "the top-up was not delivered")
    client.request("POST", "/api/projects", {"title": "Forged", "description": ""}, 403,
                   {"X-CSRF-Token": "forged"})
    outsider.request("GET", "/api/top-ups/" + funded["topUpId"], expected=404)
    client.request("GET", "/api/catalog", expected=403, headers={"Origin": "https://untrusted.invalid"})
    project_op = client.command("POST", "/api/projects", {"title": "Signed POC", "description": "Integration flow"})
    project_id = project_op["receipt"]["createdEntityId"]
    project_path = "/api/projects/" + project_id
    project = client.request("GET", project_path)
    require(project["coordinator"] == coordinator_account, "wrong coordinator selected")
    exercise_project_brief(client, coordinator, worker, outsider, project_path)
    require(outsider.request("GET", "/api/projects") == [], "project list leaked another client's project")
    year, week_number, _ = (date.today() + timedelta(weeks=2)).isocalendar()
    week = {"isoYear": year, "week": week_number}
    window = {"start": week, "end": week}
    require(project["planning"]["status"] == "Accepted", "planning cannot start directly")
    definition = {
        "title": "Implementation", "description": "One milestone",
        "milestones": [{"key": key, "title": f"Ship {key}", "window": window,
                        "coordinatorFee": "100", "coordinatorMinutes": 60,
                        "requirements": [{"key": 1, "roleId": 2, "skillIds": [1, 5, 13],
                                          "minutes": 120, "budget": "900"}]}
                       for key in range(1, milestones + 1)],
    }
    coordinator.command("POST", project_path + "/proposals", definition)
    project = client.request("GET", project_path)
    proposal = project["proposals"][0]
    proposal_path = project_path + "/proposals/" + proposal["proposalId"]
    milestone = proposal["milestones"][0]
    storage_path = project_path + "/task-storages/" + milestone["taskStorage"]["taskStorageId"]
    task = {"title": "Implement", "description": "Tracked separately from budget", "taskType": "Task",
            "priority": "Medium", "status": "ToDo", "assignees": [],
            "estimatedMinutes": 120, "loggedMinutes": 0, "dueAt": None}
    coordinator.command("POST", storage_path + "/tasks", task)
    coordinator.command("POST", proposal_path + "/submit")
    project = client.request("GET", project_path)
    client.command("POST", project_path + "/planning/accept-delivery", {"expectedRevision": project["planning"]["revision"]})
    require(coordinator.request("GET", "/api/balance")["available"] == "0", "plan acceptance transferred funds")
    project = client.request("GET", project_path)
    client.command("POST", proposal_path + "/approve", {"expectedRevision": project["proposals"][0]["revision"]})
    project = client.request("GET", project_path)
    milestone = project["proposals"][0]["milestones"][0]
    require(milestone["status"] == "InProgress", "execution did not start")
    require(milestone["assignments"] == [{"requirementKey": 1, "worker": worker_account}], "skills/mode assignment failed")
    require(worker.request("GET", project_path + "/brief") == client.request("GET", project_path + "/brief"),
            "assigned worker cannot read the client brief")
    return (client, coordinator, worker, password, coordinator_account, worker_account,
            project_id, project_path, storage_path, milestone, task)


def exercise(base, admin_password, _api):
    (client, coordinator, worker, password, coordinator_account, worker_account,
     _project_id, project_path, storage_path, milestone, task) = prepare_single(base, admin_password)
    task_id = milestone["taskStorage"]["tasks"][0]["taskId"]
    task["assignees"] = [worker_account]
    coordinator.command("PUT", storage_path + "/tasks/" + str(task_id), task)
    progress = worker.command("PATCH", storage_path + f"/tasks/{task_id}/progress", {"status": "Done", "loggedMinutes": 999})
    require(progress["receipt"] is None and progress["taskResult"]["outcome"]["type"] == "Success",
            "local progress fabricated a core receipt")
    milestone_path = project_path + "/milestones/" + milestone["milestoneId"]
    submission = coordinator.command("POST", milestone_path + "/request-completion", {
        "deliverable": {"url": "https://example.test/delivery"},
    })
    acceptance = {"submissionId": submission["receipt"]["createdEntityId"]}
    key = "0x" + secrets.token_hex(16)
    first = client.command("POST", milestone_path + "/accept-completion", acceptance, key)
    replay = client.command("POST", milestone_path + "/accept-completion", acceptance, key)
    require(first == replay, "idempotent replay failed")
    balances = [int(actor.request("GET", "/api/balance")["available"]) for actor in (client, coordinator, worker)]
    require(balances == [9000, 90, 890] and sum(map(held, balances)) == 10000 + MINIMUM,
            "escrow payout conservation failed")
    project = client.request("GET", project_path)
    require(project["executionEscrow"] == "0", "settled funds left in escrow")
    directory = {entry["account"]: entry for entry in client.request("GET", "/api/workers")}
    require(directory[worker_account]["workerScore"] == {"weightedScoreSum": "0", "ratedMinutes": 0},
            "settlement must not fabricate a worker vote")
    require(directory[coordinator_account]["coordinatorScore"] == {"weightedScoreSum": "0", "ratedMinutes": 0},
            "settlement must not fabricate a coordinator vote")
    for account, committed in ((worker_account, 120), (coordinator_account, 60)):
        calendar = directory[account]["calendar"]
        require("reservations" not in calendar, "worker directory leaked reservation project identifiers")
        require(sum(item["minutes"] for item in calendar["committedMinutes"]) == committed,
                "completion restored consumed calendar capacity")
    before_account = worker.session["accountId"]
    worker.request("POST", "/api/auth/password", {"currentPassword": password, "newPassword": secrets.token_urlsafe(24)}, 204)
    require(worker.request("GET", "/api/auth/session")["accountId"] == before_account, "password change replaced wallet")
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        notifications = client.request("GET", "/api/notifications?after=0")["notifications"]
        if len(notifications) > 1:
            break
        time.sleep(0.1)
    require(len(notifications) > 1, "durable event ingestion produced no notifications")
    notification = client.first_sse_after(notifications[0]["notificationId"])
    replayed = client.first_sse_after(notifications[0]["notificationId"])
    require(replayed == notification and notification["readAt"] is None, "SSE replay changed unread state")
    client.request("POST", f"/api/notifications/{notification['notificationId']}/read")
    require(client.first_sse_after(notifications[0]["notificationId"])["readAt"] is not None,
            "explicit notification read was not persisted")
    client.request("POST", "/api/auth/logout", expected=204)
    client.request("GET", "/api/auth/session", expected=401)


def exercise_dispute(base, admin_password, api):
    """Signed public flow: submit, reject, open, freeze, read, answer and resolve,
    then the same on the second milestone."""
    (client, coordinator, worker, password, _coordinator_account, worker_account,
     project_id, project_path, storage_path, milestone, task) = prepare_single(base, admin_password, 2)
    milestone_path = project_path + "/milestones/" + milestone["milestoneId"]
    reference = {"url": "https://example.test/dispute-evidence"}
    balances_before = [actor.request("GET", "/api/balance") for actor in (client, coordinator, worker)]
    submission = coordinator.command("POST", milestone_path + "/request-completion", {
        "deliverable": {"url": "https://example.test/delivery"},
    })
    submission_id = submission["receipt"]["createdEntityId"]
    client.command("POST", f"/api/completion-submissions/{submission_id}/rejection",
                   {"evidence": reference})
    changed = client.request("GET", project_path)
    changed_milestone = changed["proposals"][0]["milestones"][0]
    require(changed_milestone["status"] == "ChangesRequested", "rejection did not request changes")
    require(changed["activeDisputeId"] is None, "rejection opened a dispute implicitly")

    anonymous = Client(base)
    opening = {"projectId": project_id, "milestoneId": milestone["milestoneId"],
               "rejectedSubmissionId": submission_id, "reason": "Written dispute: ipfs://supporting-notes"}
    anonymous.request("POST", "/api/disputes", opening, 401)
    if os.environ.get("KREIVO_COMMUNITY_GOVERNANCE") == "true":
        dispute_id = open_with_a_passkey(base, api, client, password, opening)
    else:
        opened = client.command("POST", "/api/disputes", opening)
        dispute_id = opened["receipt"]["createdEntityId"]

    frozen = client.request("GET", project_path)
    frozen_milestone = frozen["proposals"][0]["milestones"][0]
    require(frozen["activeDisputeId"] == dispute_id, "project does not link its active dispute")
    require(frozen_milestone["status"] == "Disputed" and frozen_milestone["frozen"],
            "opening did not freeze the milestone")
    public = anonymous.request("GET", f"/api/disputes/{dispute_id}")
    require(set(public) == {"dispute", "milestone"}, "public case leaked unrelated state")
    require(public["dispute"]["rejectedSubmissionId"] == submission_id,
            "public case points to the wrong submission")
    require(public["dispute"]["response"] is None, "new case already has a response")

    blocked = client.command("POST", project_path + "/cancel", {"reason": "blocked"},
                             expected_outcome="Failed")
    require(blocked["receipt"]["outcome"]["code"] == "project_disputed",
            "project mutation bypassed the dispute freeze")
    presentation = anonymous.request("GET", f"/api/disputes/{dispute_id}/presentation")
    require(presentation["presentation"]["openingReason"] == opening["reason"], "written opening lost")
    for actor, kind in ((coordinator, "RESPONSE"), (client, "ADDITIONAL"), (coordinator, "RESPONSE")):
        payload = {"entryId": "0x" + secrets.token_hex(16), "content": "Written intervention", "argumentType": kind}
        endpoint = f"/api/disputes/{dispute_id}/arguments"
        saved = actor.request("POST", endpoint, payload, 201)
        require(actor.request("POST", endpoint, payload) == saved, "entry retry changed the record")
        actor.request("POST", endpoint, {**payload, "content": "edited"}, 409)
    arguments = anonymous.request("GET", f"/api/disputes/{dispute_id}/arguments")
    require(len(arguments["items"]) == 3, "multiple arguments were not retained")
    message = {"entryId": "0x" + secrets.token_hex(16), "content": "Private conversation", "argumentType": "MESSAGE"}
    client.request("POST", f"/api/disputes/{dispute_id}/messages", message, 201)
    require(len(coordinator.request("GET", f"/api/disputes/{dispute_id}/messages")["items"]) == 1,
            "counterparty cannot read the private channel")
    anonymous.request("GET", f"/api/disputes/{dispute_id}/messages", expected=401)
    worker.request("GET", f"/api/disputes/{dispute_id}/messages", expected=404)
    require(all(item["argumentType"] != "MESSAGE" for item in arguments["items"]), "private channel leaked")
    balances_after = [actor.request("GET", "/api/balance") for actor in (client, coordinator, worker)]
    require(balances_after == balances_before, "dispute opening or response moved funds")

    admin = Client(base)
    admin.authenticate("/api/auth/login", {"username": "admin", "password": admin_password})
    resolution_path = f"/api/admin/disputes/{dispute_id}/resolution"
    client.request("POST", resolution_path, {"workerPercent": 37}, 403)
    admin.request("POST", resolution_path, {"workerPercent": 101}, 400)
    if os.environ.get("KREIVO_COMMUNITY_GOVERNANCE") == "true":
        # The community's referenda decide in the operator's place.
        refused = admin.command("POST", resolution_path, {"workerPercent": 37}, expected_outcome="Failed")
        require(refused["receipt"]["outcome"]["code"] == "dispute_resolver_required",
                "the operator decided a dispute the community governs")
        require(anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]["status"] == "Open",
                "a refused decision closed the dispute")
        decide_by_referendum(anonymous, client, coordinator, worker, dispute_id, project_path)
        return
    # Without governance a claim is a request the operator sees; a party's
    # newer request replaces its older one.
    claims = f"/api/disputes/{dispute_id}/claims"
    worker.request("POST", claims, {"workerPercent": 100}, 403)
    client.command("POST", claims, {"workerPercent": 20})
    coordinator.command("POST", claims, {"workerPercent": 60})
    client.command("POST", claims, {"workerPercent": 30})
    case = anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]
    require(case["decider"] == "Operator"
            and [(c["workerPercent"], c["status"], c["referendum"]) for c in case["claims"]]
            == [(30, "Requested", None), (60, "Requested", None), (20, "Closed", None)],
            f"the requests stand as {case['claims']}")
    # A coordinator off the project decides while the Dao has no governance,
    # once the other party answered: 5 % of the coordinator's fee of 100 and
    # the worker's budget of 900, and the rest of the milestone's 1000 back to
    # the client, who paid 2000 for both. The coordinator's 5 is below the
    # minimum, so the Dao first gives the coordinator's empty account the
    # minimum.
    decide = f"/api/disputes/{dispute_id}/resolution"
    password = secrets.token_urlsafe(24)
    deciders = []
    for name in ("decider", "outsider"):
        actor = Client(base)
        actor.authenticate("/api/auth/register", {"username": name + secrets.token_hex(4),
                                                  "password": password, "displayName": name})
        deciders.append(actor)
    decider, outsider = deciders
    decider.command("POST", "/api/workers", {
        "displayName": "decider", "qualifications": {"roleIds": [3], "skillIds": [1]},
        "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
    })
    admin.command("POST", "/api/admin/coordinators", {"account": decider.session["accountId"]})
    decider.command("PUT", "/api/workers/me/mode", {"mode": "Coordinator"})
    anonymous.request("POST", decide, {"workerPercent": 37}, 401)
    for actor, code in ((decider, "dispute_answer_pending"), (outsider, "dispute_resolver_required"),
                        (coordinator, "dispute_party_cannot_decide"), (worker, "dispute_party_cannot_decide"),
                        (client, "dispute_party_cannot_decide")):
        refused = actor.command("POST", decide, {"workerPercent": 37}, expected_outcome="Failed")
        require(refused["receipt"]["outcome"]["code"] == code,
                f"expected {code}, got {refused['receipt']['outcome'].get('code')}")
    listed = anonymous.request("GET", "/api/disputes?status=Open")
    require([item["disputeId"] for item in listed] == [dispute_id], "the open disputes are not listed")
    anonymous.request("GET", "/api/disputes?status=Open&claim=Requested", expected=400)
    coordinator.command("POST", f"/api/disputes/{dispute_id}/response", {"evidence": reference})
    decider.command("POST", decide, {"workerPercent": 5})
    require(anonymous.request("GET", "/api/disputes?status=Open") == [], "a resolved dispute is listed open")
    balances = [int(actor.request("GET", "/api/balance")["available"]) for actor in (client, coordinator, worker)]
    require(balances == [8950, 5, 35], f"the split paid {balances}")
    case = anonymous.request("GET", f"/api/disputes/{dispute_id}")
    resolution = case["dispute"]["resolution"]
    require(case["dispute"]["status"] == "Resolved" and resolution["workerPercent"] == 5,
            "the dispute does not show its decision")
    require(resolution["decidedBy"] == decider.session["accountId"], "the coordinator did not decide")
    require(case["milestone"]["status"] == "Resolved" and not case["milestone"]["frozen"],
            "the milestone stayed disputed")
    deadline = time.monotonic() + 60
    while any(claim["status"] != "Closed" for claim in case["dispute"]["claims"]):
        require(time.monotonic() < deadline, "the decision left requests open")
        time.sleep(3)
        case = anonymous.request("GET", f"/api/disputes/{dispute_id}")
    # The watcher, which closed the requests, does not tell of the decision again.
    resolved = [event for event in notified(client)
                if event["kind"] == "DisputeResolved" and event["entityId"] == dispute_id]
    require(len(resolved) == 1, f"the client was told of the decision {len(resolved)} times")
    project = client.request("GET", project_path)
    second = project["proposals"][0]["milestones"][1]
    require(project["activeDisputeId"] is None and not project["completed"]
            and project["executionEscrow"] == "1000" and second["status"] == "InProgress",
            "the project did not continue after the decision")
    again = admin.command("POST", resolution_path, {"workerPercent": 37}, expected_outcome="Failed")
    require(again["receipt"]["outcome"]["code"] == "invalid_dispute_target", "a dispute was decided twice")
    history = anonymous.request("GET", f"/api/disputes/{dispute_id}/history")
    require(history["milestone"]["state"] == "Resolved"
            and any(event["eventType"] == "DisputeResolved" for event in history["events"]),
            "the history does not show the decision")
    late = {"entryId": "0x" + secrets.token_hex(16), "content": "Too late", "argumentType": "ADDITIONAL"}
    client.request("POST", f"/api/disputes/{dispute_id}/arguments", late, 409)

    # The tasks of the resolved milestone stay as the decision saw them.
    kept = coordinator.command("POST", storage_path + "/tasks", {**task, "title": "Late"},
                               expected_outcome="Failed")
    require((kept.get("receipt") or kept.get("taskResult"))["outcome"]["code"] == "invalid_milestone_state",
            "a resolved milestone's tasks changed")
    # The decision lifted the dispute's hold on the project's tasks.
    second_storage = project_path + "/task-storages/" + second["taskStorage"]["taskStorageId"]
    coordinator.command("POST", second_storage + "/tasks", {**task, "title": "Continue"})
    second_path = project_path + "/milestones/" + second["milestoneId"]
    submitted = coordinator.command("POST", second_path + "/request-completion", {
        "deliverable": {"url": "https://example.test/second-delivery"},
    })
    second_submission = submitted["receipt"]["createdEntityId"]
    client.command("POST", f"/api/completion-submissions/{second_submission}/rejection",
                   {"evidence": reference})
    reopened = client.command("POST", "/api/disputes", {
        "projectId": project_id, "milestoneId": second["milestoneId"],
        "rejectedSubmissionId": second_submission, "reason": "Second dispute", "workerPercent": 0})
    second_dispute = reopened["receipt"]["createdEntityId"]
    opening_claims = anonymous.request("GET", f"/api/disputes/{second_dispute}")["dispute"]["claims"]
    require([(c["workerPercent"], c["status"]) for c in opening_claims] == [(0, "Requested")],
            f"the opening's claim stands as {opening_claims}")
    admin.command("POST", f"/api/admin/disputes/{second_dispute}/resolution", {"workerPercent": 100})
    balances = [int(actor.request("GET", "/api/balance")["available"]) for actor in (client, coordinator, worker)]
    # The client's minimum, and the one the Dao gave the coordinator.
    require(balances == [8950, 105, 935] and sum(map(held, balances)) == 10000 + 2 * MINIMUM,
            f"the second split paid {balances}")
    project = client.request("GET", project_path)
    require(project["completed"] and project["executionEscrow"] == "0", "the project did not complete")
    for case_id, percent in ((dispute_id, 5), (second_dispute, 100)):
        case = anonymous.request("GET", f"/api/disputes/{case_id}")
        require(case["dispute"]["resolution"]["workerPercent"] == percent, "a dispute lost its decision")
def open_with_a_passkey(base, api, client, password, opening):
    """Under governance a claim and a vote are referenda, which a passkey's
    session cannot sign: it opens the dispute, but without a claim."""
    passkey, _ = add_a_passkey(api, client, password)
    with_passkey = log_in_with_the_passkey(base, passkey, client.username, client.session)
    refused = with_passkey.command("POST", "/api/disputes", {**opening, "workerPercent": 0},
                                   expected_outcome="Failed")
    require(refused["receipt"]["outcome"]["code"] == "password_session_required",
            "a passkey's session opened a dispute with a claim")
    opened = with_passkey.command("POST", "/api/disputes", opening)
    dispute_id = opened["receipt"]["createdEntityId"]
    for path, body in (("claims", {"workerPercent": 0}), ("votes", {"aye": True})):
        refused = with_passkey.command("POST", f"/api/disputes/{dispute_id}/{path}", body,
                                       expected_outcome="Failed")
        require(refused["receipt"]["outcome"]["code"] == "password_session_required",
                f"a passkey's session was not refused at {path}")
    # The account's chain session is its latest login's: until the password
    # logs in again, its password session is refused too.
    refused = client.command("POST", f"/api/disputes/{dispute_id}/claims", {"workerPercent": 0},
                             expected_outcome="Failed")
    require(refused["receipt"]["outcome"]["code"] == "password_session_required",
            "a password session claimed through a passkey's chain session")
    client.authenticate("/api/auth/login", {"username": client.username, "password": password})
    return dispute_id


def claim_reaches(anonymous, dispute_id, statuses, timeout=900):
    """The dispute once its latest claim stands at one of `statuses`. The
    provider looks at referenda every 30 seconds, and a referendum's periods
    pass only once the wall clock catches up with the fork's, which each
    transaction moves six seconds."""
    deadline = time.monotonic() + timeout
    while True:
        dispute = anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]
        latest = dispute["claims"][0]["status"] if dispute["claims"] else None
        if latest in statuses:
            return dispute
        require(time.monotonic() < deadline, f"the claim stayed {latest}, not {statuses}")
        time.sleep(3)


def decide_by_referendum(anonymous, client, coordinator, worker, dispute_id, project_path):
    """The community decides: the members reject the client's claim of 0 %,
    then pass the coordinator's claim of 5 %."""
    claims = f"/api/disputes/{dispute_id}/claims"
    votes = f"/api/disputes/{dispute_id}/votes"
    case = anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]
    require(case["decider"] == "Community" and case["claims"] == [], "the case does not say the community decides")
    worker.request("POST", claims, {"workerPercent": 100}, 403)
    client.command("POST", claims, {"workerPercent": 0})
    again = coordinator.command("POST", claims, {"workerPercent": 50}, expected_outcome="Failed")
    require(again["receipt"]["outcome"]["code"] == "dispute_claim_live", "two claims ran at once")
    early = worker.command("POST", votes, {"aye": False}, expected_outcome="Failed")
    require(early["receipt"]["outcome"]["code"] == "dispute_claim_not_deciding", "a vote came before the decision")
    claim_reaches(anonymous, dispute_id, {"Deciding"})
    listed = anonymous.request("GET", "/api/disputes?claim=Deciding")
    require([item["disputeId"] for item in listed] == [dispute_id]
            and listed[0]["claims"][0]["status"] == "Deciding", "the listing misses the claim")
    outsider = Client(anonymous.base)
    outsider.authenticate("/api/auth/register", {"username": "voter" + secrets.token_hex(8),
                                                 "password": secrets.token_urlsafe(24), "displayName": "Outsider"})
    refused = outsider.command("POST", votes, {"aye": True}, expected_outcome="Failed")
    require(refused["receipt"]["outcome"]["code"] == "voter_not_eligible", "an unproven member voted")
    worker.command("POST", votes, {"aye": False})
    # The coordinator claims until the rejection lets it: a claim, not the
    # provider's watch, is then most likely the first to see the rejection.
    deadline = time.monotonic() + 900
    while True:
        attempt = coordinator.command("POST", claims, {"workerPercent": 5}, expected_outcome=None)
        outcome = attempt["receipt"]["outcome"]
        if outcome["type"] == "Success":
            break
        require(outcome["code"] == "dispute_claim_live" and time.monotonic() < deadline,
                f"the second claim failed with {outcome.get('code')}")
        time.sleep(2)
    rejected = anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]
    require(rejected["claims"][1]["status"] == "Rejected" and rejected["status"] == "Open",
            f"the first claim ended {rejected['claims'][1]['status']}")
    claim_reaches(anonymous, dispute_id, {"Deciding"})
    for member in (coordinator, worker):
        member.command("POST", votes, {"aye": True})
    approved = claim_reaches(anonymous, dispute_id, {"Approved", "Failed", "Closed"})
    require(approved["claims"][0]["status"] == "Approved", f"the claim ended {approved['claims'][0]['status']}")
    deadline = time.monotonic() + 90
    while anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]["status"] != "Resolved":
        require(time.monotonic() < deadline, "the approved claim did not resolve the dispute")
        time.sleep(3)
    balances = [int(actor.request("GET", "/api/balance")["available"]) for actor in (client, coordinator, worker)]
    require(balances == [8950, 5, 35], f"the community's split paid {balances}")
    case = anonymous.request("GET", f"/api/disputes/{dispute_id}")["dispute"]
    require(case["resolution"]["workerPercent"] == 5, "the dispute does not show the community's decision")
    late = client.command("POST", claims, {"workerPercent": 10}, expected_outcome="Failed")
    require(late["receipt"]["outcome"]["code"] == "invalid_dispute_target", "a resolved dispute took a claim")
    deadline = time.monotonic() + 60
    while True:
        kinds = {event["kind"] for event in notified(client)}
        if {"DisputeClaimRejected", "DisputeClaimApproved", "DisputeResolved"} <= kinds:
            break
        require(time.monotonic() < deadline, f"the client was told only {sorted(kinds)}")
        time.sleep(3)
    project = client.request("GET", project_path)
    require(project["activeDisputeId"] is None, "the project stayed disputed")


def exercise_multi_milestone(base, admin_password, _api):
    """Legacy-sized teams, with the approved all-skills and weekly-capacity rules."""
    admin = Client(base)
    admin.authenticate("/api/auth/login", {"username": "admin", "password": admin_password})
    people = []
    password = secrets.token_urlsafe(24)
    for index in range(13):  # Client, two coordinators, five available and five unavailable workers.
        actor = Client(base, ORIGINS[index % 2])
        actor.authenticate("/api/auth/register", {
            "username": "teams" + secrets.token_hex(8), "password": password,
            "displayName": f"Team participant {index}",
        })
        people.append(actor)
    client = people[0]
    coordinators, workers, unavailable = people[1:3], people[3:8], people[8:13]
    for index, actor in enumerate(people[1:]):
        # Every worker has the common skill, but only its own slot's second skill.
        skills = list(range(1, 7)) if index < 2 else [1, 2 + (index - 2) % 5]
        actor.command("POST", "/api/workers", {
            "displayName": actor.session["displayName"],
            "qualifications": {"roleIds": [3], "skillIds": skills},
            "calendar": {"defaultWeeklyMinutes": 600 if index < 7 else 0, "overrides": []},
        })
    for actor in coordinators:
        admin.command("POST", "/api/admin/coordinators", {"account": actor.session["accountId"]})
        actor.command("PUT", "/api/workers/me/mode", {"mode": "Coordinator"})
    require(client.top_up(20000)["status"] == "delivered", "the top-up was not delivered")
    operation = client.command("POST", "/api/projects", {"title": "Four milestones", "description": "Teams 5/3/4/2"})
    project_path = "/api/projects/" + operation["receipt"]["createdEntityId"]
    project = client.request("GET", project_path)
    coordinator = next(actor for actor in coordinators if actor.session["accountId"] == project["coordinator"])
    teams = ((0, 1, 2, 3, 4), (0, 1, 2), (0, 1, 3, 4), (0, 2))
    windows = []
    for offset in range(4):
        year, week_number, _ = (date.today() + timedelta(weeks=2 + offset)).isocalendar()
        week = {"isoYear": year, "week": week_number}
        windows.append({"start": week, "end": week})
    require(project["planning"]["status"] == "Accepted", "planning cannot start directly")
    definition = {"title": "Multi-team implementation", "description": "Four independently tracked milestones", "milestones": []}
    for index, team in enumerate(teams):
        definition["milestones"].append({
            "key": index + 1, "title": f"Milestone {index + 1}", "window": windows[index],
            "coordinatorFee": "100", "coordinatorMinutes": 30 * (index + 1),
            "requirements": [{"key": slot + 1, "roleId": 2, "skillIds": [1, slot + 2],
                              "minutes": 60 * (index + 1), "budget": "900"} for slot in team],
        })
    coordinator.command("POST", project_path + "/proposals", definition)
    project = client.request("GET", project_path)
    proposal = project["proposals"][0]
    proposal_path = project_path + "/proposals/" + proposal["proposalId"]
    storages = [item["taskStorage"]["taskStorageId"] for item in proposal["milestones"]]
    require(len(storages) == len(set(storages)) == 4, "milestones do not own four distinct task storages")
    definition["description"] = "Updated draft retains its milestone storages"
    coordinator.command("PUT", proposal_path, definition)
    edited = client.request("GET", project_path)["proposals"][0]
    require([item["taskStorage"]["taskStorageId"] for item in edited["milestones"]] == storages,
            "draft editing replaced milestone storages")
    for index, team in enumerate(teams):
        for slot in team:
            coordinator.command("POST", f"/api/task-storages/{storages[index]}/tasks", {
                "title": f"Slot {slot + 1}", "description": "Contractual time is independent of logged time",
                "taskType": "Task", "priority": "Medium", "status": "ToDo", "assignees": [],
                "estimatedMinutes": 60 * (index + 1), "loggedMinutes": 0, "dueAt": None,
            })
    direct_storage = coordinator.request("GET", f"/api/task-storages/{storages[0]}")
    require(len(direct_storage["tasks"]) == 5, "direct task-storage route disagrees with project")
    first_task = direct_storage["tasks"][0]
    first_task_path = f"/api/task-storages/{storages[0]}/tasks/{first_task['taskId']}"
    require(coordinator.request("GET", first_task_path) == first_task,
            "direct task read disagrees with storage")
    project_task = client.request("GET", project_path)["proposals"][0]["milestones"][0]["taskStorage"]["tasks"][0]
    require(project_task == first_task, "project read disagrees with direct task read")
    other_coordinator = next(actor for actor in coordinators if actor is not coordinator)
    other_coordinator.request("PUT", first_task_path, first_task["task"], expected=404)
    coordinator.command("POST", proposal_path + "/submit")
    project = client.request("GET", project_path)
    client.command("POST", project_path + "/planning/accept-delivery", {"expectedRevision": project["planning"]["revision"]})
    project = client.request("GET", project_path)
    client.command("POST", proposal_path + "/approve", {"expectedRevision": project["proposals"][0]["revision"]})
    project = client.request("GET", project_path)
    require(project["executionEscrow"] == "13000", "full four-milestone execution budget was not locked")
    require(project["paymentAsset"] == {"asset": PAYMENT_ASSET["asset"], "minimum": PAYMENT_ASSET["minimum"]},
            "the approved project does not name its payment asset")
    milestones = project["proposals"][0]["milestones"]
    require([item["taskStorage"]["taskStorageId"] for item in milestones] == storages,
            "approval replaced milestone storages")
    require([len(item["assignments"]) for item in milestones] == [5, 3, 4, 2], "team sizes differ from 5/3/4/2")
    require([item["status"] for item in milestones] ==
            ["InProgress", "NotStarted", "NotStarted", "NotStarted"],
            "milestones did not activate sequentially")
    expected_minutes = [0] * 5
    expected_scores = [0] * 5
    expected_balances = [0] * 5
    expected_coordinator_balance = 0
    escrow = 13000
    for index, (milestone, team) in enumerate(zip(milestones, teams)):
        expected = [{"requirementKey": slot + 1, "worker": workers[slot].session["accountId"]} for slot in team]
        require(milestone["assignments"] == expected, "all-skills, mode, capacity or distinct-slot matching failed")
        require(client.request("GET", project_path)["proposals"][0]["milestones"][index]["status"]
                == "InProgress", "current milestone did not start execution")
        tasks = milestone["taskStorage"]["tasks"]
        require(len(tasks) == len(team), "tasks leaked between milestone storages")
        for task, slot in zip(tasks, team):
            path = project_path + f"/task-storages/{storages[index]}/tasks/{task['taskId']}"
            definition = dict(task["task"])
            definition["assignees"] = [workers[slot].session["accountId"]]
            coordinator.command("PUT", path, definition)
            workers[slot].command("PATCH", path + "/progress", {"status": "Done", "loggedMinutes": 999})
        path = project_path + "/milestones/" + milestone["milestoneId"]
        submission = coordinator.command("POST", path + "/request-completion", {
            "deliverable": {"url": "https://example.test/delivery"},
        })
        requested = client.request("GET", project_path)["proposals"][0]["milestones"][index]
        require(requested["status"] == "CompletionRequested", "completion request was not recorded")
        require(client.request("GET", project_path)["executionEscrow"] == str(escrow), "request prematurely paid escrow")
        acceptance = {"submissionId": submission["receipt"]["createdEntityId"]}
        key = "0x" + secrets.token_hex(16)
        first = client.command("POST", path + "/accept-completion", acceptance, key)
        require(client.command("POST", path + "/accept-completion", acceptance, key) == first,
                "multi-milestone acceptance replay changed receipt")
        escrow -= 100 + 900 * len(team)
        expected_coordinator_balance += int(milestone["definition"]["coordinatorFee"])
        for slot, requirement in zip(team, milestone["definition"]["requirements"]):
            expected_balances[slot] += int(requirement["budget"])
        project = client.request("GET", project_path)
        require(project["executionEscrow"] == str(escrow), "milestone settlement consumed the wrong escrow")
        require([item["status"] for item in project["proposals"][0]["milestones"]]
                == ["Completed"] * (index + 1)
                + (["InProgress"] if index < 3 else [])
                + ["NotStarted"] * max(0, 2 - index), "settlement changed milestone sequence")
        require(project["completed"] == (index == 3), "project completion did not follow final milestone")
        balances = [int(actor.request("GET", "/api/balance")["available"]) for actor in people]
        require(balances[0] == 7000 and sum(map(held, balances)) + escrow == 20000 + MINIMUM,
                "multi-team token conservation failed")
        require(list(map(held, balances[3:8])) == expected_balances and balances[8:] == [0] * 5,
                "wrong workers received payments")
        require(held(int(coordinator.request("GET", "/api/balance")["available"]))
                == expected_coordinator_balance,
                "coordinator fee missing or duplicated")
        directory = {entry["account"]: entry for entry in client.request("GET", "/api/workers")}
        for slot, worker in enumerate(workers):
            require(directory[worker.session["accountId"]]["workerScore"] == {
                "weightedScoreSum": str(expected_scores[slot]), "ratedMinutes": expected_minutes[slot]},
                "reputation did not accumulate committed minutes exactly once")
        require(directory[coordinator.session["accountId"]]["coordinatorScore"] == {
            "weightedScoreSum": "0", "ratedMinutes": 0},
            "coordinator reputation differs from accepted coordination minutes")
    for slot, worker in enumerate(workers):
        calendar = directory[worker.session["accountId"]]["calendar"]
        expected = [{"week": windows[index]["start"], "minutes": 60 * (index + 1)}
                    for index, team in enumerate(teams) if slot in team]
        require(calendar["committedMinutes"] == expected, "weekly reservations differ from contractual team assignments")
    for worker in unavailable:
        require(directory[worker.session["accountId"]]["calendar"]["committedMinutes"] == [],
                "unavailable worker was booked")
    other_coordinator = next(actor for actor in coordinators if actor is not coordinator)
    other = directory[other_coordinator.session["accountId"]]
    require(other["calendar"]["committedMinutes"] == [] and other["coordinatorScore"] == {
        "weightedScoreSum": "0", "ratedMinutes": 0}, "unselected coordinator acquired commitments or reputation")


def exercise_profiles_passkeys(base, owner, outsider, password):
    profile = {"name": "Example client", "company": "Example Ltd",
               "contactEmail": None,
               "department": "Private department", "website": "https://example.test",
               "description": "Public summary", "location": "Madrid", "languages": ["es"]}
    owner.request("PUT", "/api/profiles/me", {"section": "client", "profile": profile})
    own = owner.request("GET", "/api/profiles/me")
    require(own["client"] == profile and own["worker"] is None, "owner profile was not persisted")
    public = Client(base).request("GET", "/api/profiles/" + owner.session["principalId"])
    require(public["client"]["company"] == profile["company"], "public client profile missing")
    require("department" not in public["client"] and "email" not in json.dumps(public)
            and "csrfToken" not in json.dumps(public), "public profile exposed private fields")
    require(outsider.request("GET", "/api/profiles/me")["client"] is None,
            "another principal read the owner's private profile")
    owner.request("PUT", "/api/profiles/me", {"section": "client", "profile": {
        **profile, "isAdmin": True}}, 422)

    image = bytes.fromhex(
        "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489"
        "0000000b49444154789c6300010000050001a5f645400000000049454e44ae426082")
    upload = urllib.request.Request(
        base + "/api/profiles/me/client/image", data=image, method="PUT",
        headers={"Origin": owner.origin, "X-CSRF-Token": owner.session["csrfToken"],
                 "Content-Type": "image/png"})
    with owner.opener.open(upload, timeout=10) as response:
        require(response.status == 204, "profile image upload failed")
    public_image = urllib.request.Request(
        base + "/api/profiles/" + owner.session["principalId"] + "/client/image")
    with Client(base).opener.open(public_image, timeout=10) as response:
        require(response.read() == image and response.headers.get("Content-Type") == "image/png",
                "public profile image disagrees with uploaded bytes")

    anonymous = Client(base)
    anonymous.request("POST", "/api/auth/passkeys/register/options",
                      {"currentPassword": password}, 401)
    owner.request("POST", "/api/auth/passkeys/register/options",
                  {"currentPassword": "incorrect-password"}, 401)
    options = owner.request("POST", "/api/auth/passkeys/register/options",
                            {"currentPassword": password})
    require(options["ceremonyId"] and options["options"], "passkey options were not issued")
    require(owner.request("GET", "/api/auth/passkeys") == [],
            "unverified passkey options created a credential")
    anonymous.request("POST", "/api/auth/passkeys/login/verify",
                      {"ceremonyId": "missing", "credential": {}}, (400, 401, 422))
    anonymous.request("GET", "/api/auth/session", expected=401)


def add_a_passkey(api, owner, password):
    """The owner adds a passkey with the password: the passkey and its ID."""
    before = {listed["id"] for listed in owner.request("GET", "/api/auth/passkeys")}
    passkey = SoftPasskey(api.stack, api.binaries)
    registration = owner.request("POST", "/api/auth/passkeys/register/options",
                                 {"currentPassword": password})
    owner.request("POST", "/api/auth/passkeys/register/verify", {
        "ceremonyId": registration["ceremonyId"],
        "credential": passkey.answer("create", registration["options"]),
    }, 201, timeout=DEVICE_SECONDS)
    listed = [listed["id"] for listed in owner.request("GET", "/api/auth/passkeys")]
    added = [passkey_id for passkey_id in listed if passkey_id not in before]
    require(len(listed) == len(before) + 1 and len(added) == 1,
            "the account does not list the passkey it added")
    return passkey, added[0]


def log_in_with_the_passkey(base, passkey, username, owner):
    """A login with the passkey and no password, for the account of `owner`: the client of its session."""
    visitor = Client(base)
    # A login's transaction is prepared with its options, for the account's
    # next nonce: a transaction of the account in between would void it.
    login = visitor.request("POST", "/api/auth/passkeys/login/options", {"username": username})
    proof = {"ceremonyId": login["ceremonyId"],
             "credential": passkey.answer("get", login["options"])}
    visitor.session = visitor.request("POST", "/api/auth/passkeys/login/verify", proof,
                                      timeout=DEVICE_SECONDS)
    require(visitor.session["accountId"] == owner["accountId"]
            and visitor.session["principalId"] == owner["principalId"],
            "the passkey logged into another account")
    # A ceremony is used once.
    Client(base).request("POST", "/api/auth/passkeys/login/verify", proof, 401)
    require(visitor.request("GET", "/api/auth/session")["accountId"] == owner["accountId"],
            "the passkey's session does not answer")
    return visitor


def remove_the_passkey(base, owner, username, password, passkey_id):
    """Removed with the password, the passkey is no longer listed; without
    another, the account has no passkey login."""
    path = "/api/auth/passkeys/" + passkey_id + "/remove"
    owner.request("POST", path, {"currentPassword": "incorrect-password"}, 401)
    owner.request("POST", path, {"currentPassword": password}, 204, timeout=DEVICE_SECONDS)
    remaining = [listed["id"] for listed in owner.request("GET", "/api/auth/passkeys")]
    require(passkey_id not in remaining, "the removed passkey is still listed")
    if not remaining:
        Client(base).request("POST", "/api/auth/passkeys/login/options", {"username": username}, 401)


def exercise_top_ups(owner, outsider):
    """A top-up raises what its owner may spend by its amount, once, and only
    when paid; a declined one moves nothing."""
    initial = int(owner.request("GET", "/api/balance")["available"])
    declined = owner.top_up(7, action="decline", method="bank")
    require(declined["status"] == "failed", "a declined top-up did not fail")
    require(int(owner.request("GET", "/api/balance")["available"]) == initial, "a declined top-up moved funds")
    outsider.request("GET", "/api/top-ups/" + declined["topUpId"], expected=404)
    paid = owner.top_up(25)
    require(paid["status"] == "delivered" and paid["amount"] == "25" and paid["asset"] == PAYMENT_ASSET
            and paid["destination"] == owner.session["accountId"], "the top-up's terms changed")
    require(owner.request("GET", "/api/balance")["asset"] == PAYMENT_ASSET, "the balance names another asset")
    require(int(owner.request("GET", "/api/balance")["available"]) == initial + 25,
            "the top-up did not deliver its amount exactly")


def exercise_catalog(admin, worker, outsider):
    worker.command("POST", "/api/workers", {
        "displayName": "Catalog worker", "qualifications": {"roleIds": [3], "skillIds": [1]},
        "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
    })
    catalog_before = worker.request("GET", "/api/catalog")
    skill_name = "Auxiliary skill " + secrets.token_hex(4)
    request = worker.command("POST", "/api/catalog/skill-requests",
                             {"name": skill_name, "roleIds": [3]})
    request_id = request["receipt"]["createdEntityId"]
    mine = worker.request("GET", "/api/catalog/skill-requests/me")
    require(len(mine) == 1 and mine[0]["requestId"] == request_id
            and mine[0]["status"] == "Pending", "skill request is not owner-visible")
    require(outsider.request("GET", "/api/catalog/skill-requests/me") == [],
            "another principal saw a private skill request")
    require(any(item["requestId"] == request_id for item in
                admin.request("GET", "/api/admin/catalog/skill-requests")),
            "operator cannot review the skill request")
    require(worker.request("GET", "/api/catalog")["skills"] == catalog_before["skills"],
            "pending request mutated the global catalog")
    decision_path = "/api/admin/catalog/skill-requests/" + request_id + "/decision"
    outsider.request("POST", decision_path, "Approve", 403)
    key = "0x" + secrets.token_hex(16)
    first = admin.command("POST", decision_path, "Approve", key)
    require(admin.command("POST", decision_path, "Approve", key) == first,
            "skill decision replay changed the receipt")
    repeated = admin.command("POST", decision_path, "Approve", expected_outcome="Failed")
    require(repeated["receipt"]["outcome"]["code"] == "skill_request_decided",
            "a decided request was approved twice")
    decided = worker.request("GET", "/api/catalog/skill-requests/me")[0]
    skill_id = decided["skillId"]
    catalog = worker.request("GET", "/api/catalog")
    require(decided["status"] == "Approved" and len(catalog["skills"]) == len(catalog_before["skills"]) + 1
            and sum(item["name"] == skill_name for item in catalog["skills"]) == 1
            and any(item["skillId"] == skill_id and item["roleIds"] == [3]
                    for item in catalog["skillRoles"]), "approval did not publish the skill once")
    directory = {item["account"]: item for item in worker.request("GET", "/api/workers")}
    require(skill_id not in directory[worker.session["accountId"]]["qualifications"]["skillIds"],
            "approval silently qualified the worker")
    duplicate = worker.command("POST", "/api/catalog/skill-requests",
                               {"name": "  " + skill_name.upper() + "  ", "roleIds": [3]},
                               expected_status="Rejected")
    require(duplicate["errorCode"] == "skill_name_exists",
            "normalized duplicate created a second global skill")


def exercise_auxiliary(base, admin_password, api):
    """Typed REST checks beyond the original project and dispute paths, some of them after a passkey login."""
    visitor = Client(base)
    profile = visitor.request("GET", "/api/platform")
    expected = json.loads((ROOT / "api/src/platform/default.json").read_text())
    require(profile == expected, "public platform profile differs from its startup default")
    require(profile["currency"]["decimals"] == 0, "platform changed mock amount units")
    visitor.request("GET", "/api/platform", expected=403,
                    headers={"Origin": "https://untrusted.invalid"})
    admin = Client(base)
    admin.authenticate("/api/auth/login", {"username": "admin", "password": admin_password})
    password = secrets.token_urlsafe(24)
    owner, worker, outsider = (Client(base) for _ in range(3))
    usernames = ["aux" + secrets.token_hex(8) for _ in range(3)]
    for actor, username in zip((owner, worker, outsider), usernames):
        actor.authenticate("/api/auth/register", {
            "username": username, "password": password, "displayName": "Auxiliary flow",
        })
    exercise_profiles_passkeys(base, owner, outsider, password)
    passkey, passkey_id = add_a_passkey(api, owner, password)
    # Any of the account's passkeys logs in: the older one does below.
    newer, newer_id = add_a_passkey(api, owner, password)
    # A restart ends every session and their keys are gone: after it only the
    # passkey's login opens a session for the owner, so the owner's operations
    # are signed by that session or by none.
    api.restart()
    ended = owner.request("GET", "/api/auth/session", expected=401)
    require(ended["code"] == "session_expired", f"a session the restart ended answered {ended}")
    admin.authenticate("/api/auth/login", {"username": "admin", "password": admin_password})
    for actor, username in zip((worker, outsider), usernames[1:]):
        actor.authenticate("/api/auth/login", {"username": username, "password": password})
    with_passkey = log_in_with_the_passkey(base, passkey, usernames[0], owner.session)
    with_passkey.command("POST", "/api/workers", {
        "displayName": "Signed by a passkey", "qualifications": {"roleIds": [3], "skillIds": [1]},
        "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
    })
    exercise_top_ups(with_passkey, outsider)
    owner.authenticate("/api/auth/login", {"username": usernames[0], "password": password})
    # The passkey logs in beside a session of the password's too.
    older_session = log_in_with_the_passkey(base, passkey, usernames[0], owner.session)
    newer_session = log_in_with_the_passkey(base, newer, usernames[0], owner.session)
    offered = Client(base).request("POST", "/api/auth/passkeys/login/options",
                                   {"username": usernames[0]})["options"]["publicKey"]["allowCredentials"]
    remove_the_passkey(base, owner, usernames[0], password, newer_id)
    # A removed passkey's answer is refused, even when a client offers it.
    login = Client(base).request("POST", "/api/auth/passkeys/login/options", {"username": usernames[0]})
    require(len(login["options"]["publicKey"]["allowCredentials"]) == 1,
            "the login options still offer the removed passkey")
    login["options"]["publicKey"]["allowCredentials"] = offered
    Client(base).request("POST", "/api/auth/passkeys/login/verify", {
        "ceremonyId": login["ceremonyId"],
        "credential": newer.answer("get", login["options"]),
    }, 401, timeout=DEVICE_SECONDS)
    # The removal ended the session the passkey opened, and no other.
    newer_session.request("GET", "/api/auth/session", expected=401)
    for other in (owner, with_passkey, older_session):
        other.request("GET", "/api/auth/session")
    # Asked by a session the passkey opened, the removal keeps that session.
    remove_the_passkey(base, older_session, usernames[0], password, passkey_id)
    with_passkey.request("GET", "/api/auth/session", expected=401)
    for other in (owner, older_session):
        other.request("GET", "/api/auth/session")
    exercise_catalog(admin, worker, outsider)


def scan_secret_logs(logs):
    for service, log in logs:
        log.flush()
        log.seek(0)
        output = log.read(4 * 1024 * 1024 + 1)
        require(len(output) <= 4 * 1024 * 1024, f"{service} log exceeds secret-scan limit")
        for name, marker in Client.secret_markers:
            require(marker not in output,
                    f"{service} log disclosed {name}")


def seed_development_actors(base, admin_password, _api):
    """tools/seed-dev-users.py, twice: the second run finds the actors and tops nothing up."""
    spec = importlib.util.spec_from_file_location("seed_dev_users", ROOT / "tools/seed-dev-users.py")
    seeding = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(seeding)
    # Its requests are scanned for the secrets as this module's are.
    seeding.poc.Client = Client
    first = seeding.seed(base, admin_password)
    require(seeding.seed(base, admin_password) == first,
            "a second seeding changed an actor's account or balance")


def stop_the_provider_mid_command(base, admin_password, api):
    """A command whose save fails stops the chain, the API exits, and its restart runs the command at most once."""
    require(os.geteuid() != 0, "run as a user other than root: root writes to a read-only directory")
    worker = Client(base)
    password = secrets.token_urlsafe(24)
    username = "restart" + secrets.token_hex(6)
    worker.authenticate("/api/auth/register", {
        "username": username, "password": password, "displayName": "Restart flow",
    })
    worker.command("POST", "/api/workers", {
        "displayName": "Restart worker", "qualifications": {"roleIds": [3], "skillIds": [1]},
        "calendar": {"defaultWeeklyMinutes": 600, "overrides": []},
    })
    name = "Restart skill " + secrets.token_hex(4)
    key = "0x" + secrets.token_hex(16)
    # The chain's data directory cannot be written: the command is submitted,
    # its save fails, and the API exits.
    api.chain.chmod(0o500)
    try:
        worker.request("POST", "/api/catalog/skill-requests", {"name": name, "roleIds": [3]}, 202,
                       {"Idempotency-Key": key})
        require(api.exited(60) not in (None, 0), "the API did not exit after an unsaved command")
        require(api.logged(b"the chain changed and was not saved") and api.logged(b"the chain stopped"),
                "the API exited for another reason than an unsaved command")
    finally:
        api.chain.chmod(0o700)
    api.start()
    # A restart ends every session: the command, sent again, is refused
    # unless the worker logged in again first. Either way it ran at most once.
    # Logging in a little later, as a person would, makes the refusal usual.
    time.sleep(5)
    worker.authenticate("/api/auth/login", {"username": username, "password": password})
    deadline = time.monotonic() + 120
    while True:
        operation = worker.request("GET", "/api/operations/" + key)
        if operation["status"] in ("Finalized", "Rejected", "Expired"):
            break
        require(time.monotonic() < deadline, f"the command did not settle: {operation['status']}")
        time.sleep(0.2)
    requests = worker.request("GET", "/api/catalog/skill-requests/me")
    mine = [item for item in requests if item["name"] == name]
    ran = operation["status"] == "Finalized"
    require(len(requests) == len(mine) == (1 if ran else 0),
            f"the command ran {len(mine)} times, and its operation is {operation['status']}")
    if ran:
        receipt = operation["receipt"]
        require(receipt["outcome"]["type"] == "Success"
                and receipt["createdEntityId"] == mine[0]["requestId"],
                "the receipt is not of the request that was made")
    else:
        require(operation["status"] == "Rejected" and operation.get("errorCode") == "session_expired",
                f"the command was refused for another reason than its ended session: {operation}")
    # The account is not blocked: the next command runs.
    worker.command("POST", "/api/catalog/skill-requests",
                   {"name": "After restart " + secrets.token_hex(4), "roleIds": [3]})
    print(f"  the command sent before the stop ended {operation['status']}"
          f" ({operation.get('errorCode') or 'with its receipt'})")


class Api:
    """The API process of a scenario, which a scenario may stop and start again."""

    def __init__(self, stack, binaries, environment, log, chain):
        self.stack, self.binaries, self.environment, self.log = stack, binaries, environment, log
        self.chain = chain
        self.process = None

    def start(self):
        self.process = subprocess.Popen([str(self.binaries / "api")], cwd=ROOT, stdout=self.log,
                                        stderr=self.log, env=self.environment)
        self.stack.callback(stop_process, self.process)
        self.base = f"http://{self.environment['BIND_ADDR']}"
        probe = Client(self.base)
        # The first start sets the contracts up and brings the fork's clock to today.
        deadline = time.monotonic() + 600
        while True:
            require(self.process.poll() is None, "the API exited before becoming ready")
            require(time.monotonic() < deadline, "the API was not ready within 600 seconds")
            try:
                probe.request("GET", "/ready", expected=(200, 204))
                return
            except (OSError, AssertionError):
                time.sleep(0.5)

    def restart(self):
        """Stop the API and start it again: every session ends, and its key is gone."""
        stop_process(self.process)
        require(self.process.returncode == 0, "the API did not stop cleanly when asked to")
        self.start()

    def logged(self, text):
        """Whether the API's log, over all its starts, holds `text`."""
        self.log.flush()
        self.log.seek(0)
        return text in self.log.read()

    def exited(self, seconds):
        """The API's exit code, once it exits within `seconds`; None if it runs on."""
        try:
            return self.process.wait(timeout=seconds)
        except subprocess.TimeoutExpired:
            return None


def run_on_fork(binaries, snapshot, scenario=exercise):
    """Run a scenario against one API process that runs the contracts on a Kreivo fork.

    A scenario takes the API's base URL, the administrator's password and the
    API process, which it may stop and start again.
    """
    with ExitStack() as stack:
        directory = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="digesta-e2e-fork-")))
        admin_password, derivation_secret = secrets.token_urlsafe(24), secrets.token_hex(32)
        (directory / "bootstrap-admin-password").write_text(admin_password)
        (directory / "derivation-secret").write_text(derivation_secret)
        Client.secret_markers = (("bootstrap-admin-password", admin_password.encode()),
                                 ("derivation-secret", derivation_secret.encode()))
        logs = []
        # Appended to, so that reading it while the API runs moves no write.
        log = stack.enter_context(tempfile.TemporaryFile("a+b"))
        logs.append(("api", log))
        chain = directory / "chain"
        api = Api(stack, binaries, {
            **os.environ, "BIND_ADDR": f"127.0.0.1:{available_port()}",
            "ADAPTER_DATABASE_URL": temporary_postgres(stack, directory),
            "KREIVO_URL": f"fork:{snapshot}",
            "KREIVO_DATA_DIR": str(chain),
            "KREIVO_CONTRACTS_DIR": str(ROOT / "bundles"),
            "DERIVATION_SECRET_FILE": str(directory / "derivation-secret"),
            "ALLOWED_ORIGINS": ",".join(ORIGINS), "COOKIE_SECURE": "false",
            "WEBAUTHN_RP_ID": PASSKEY_HOST, "WEBAUTHN_ORIGIN": PASSKEY_ORIGIN,
            "PAYMENT_PROVIDER": "fake", "PUBLIC_BASE_URL": ORIGINS[0],
            "BOOTSTRAP_ADMIN_USERNAME": "admin",
            "BOOTSTRAP_ADMIN_PASSWORD_FILE": str(directory / "bootstrap-admin-password"),
            "OPENAPI_PATH": str(ROOT / "api/openapi.json"),
        }, log, chain)
        api.start()
        scenario(api.base, admin_password, api)
        scan_secret_logs(logs)
        print(f"PASS fork {scenario.__name__}: REST lifecycle on a Kreivo fork")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binaries", type=Path, default=ROOT / "target/debug",
                        help="the directory of the api binary, with the soft_passkey "
                             "example under examples/")
    parser.add_argument("--kreivo-snapshot", type=Path, required=True,
                        help="the snapshot of Kreivo the API forks")
    parser.add_argument("--scenario", action="append",
                        help="run only this scenario; repeat to run several")
    arguments = parser.parse_args()
    scenarios = (exercise, exercise_multi_milestone, exercise_dispute, exercise_auxiliary,
                 seed_development_actors, stop_the_provider_mid_command)
    if arguments.scenario:
        require(set(arguments.scenario) <= {scenario.__name__ for scenario in scenarios},
                f"the scenarios are {', '.join(scenario.__name__ for scenario in scenarios)}")
        scenarios = tuple(scenario for scenario in scenarios if scenario.__name__ in arguments.scenario)
    for binary in ("api", "examples/soft_passkey"):
        require((arguments.binaries / binary).is_file(),
                f"{arguments.binaries / binary} is missing (see CONTRIBUTING.md)")
    for scenario in scenarios:
        run_on_fork(arguments.binaries.resolve(), arguments.kreivo_snapshot.resolve(), scenario)
