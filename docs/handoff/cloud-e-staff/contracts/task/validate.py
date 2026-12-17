"""离线校验 Cloud 任务单及反例。只读本目录。"""

import json
import re
import sys
from datetime import date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path

import yaml
from jsonschema import Draft202012Validator, FormatChecker

ROOT = Path(__file__).resolve().parent
BANGKOK = timezone(timedelta(hours=7))
FORMATS = FormatChecker()
RESULTS = {"success": "approved", "rejected": "rejected",
           "awaiting_approval": "awaiting_approval", "revoked": "revoked"}
ACTIVE = {"awaiting_input", "drafting", "awaiting_approval"}
# 事件对应允许的起点和唯一终点。None 表示尚未建单。
TRANSITIONS = {
    "received": ({None}, "awaiting_input"),
    "requested_date": ({"awaiting_input"}, "awaiting_input"),
    "date_provided": ({"awaiting_input"}, "drafting"),
    "handed_off": ({"drafting"}, "drafting"),
    "submitted": ({"drafting"}, "awaiting_approval"),
    "reminded": ({"awaiting_approval"}, "awaiting_approval"),
    "returned": ({"awaiting_approval"}, "drafting"),
    "approved": ({"awaiting_approval"}, "approved"),
    "rejected": (ACTIVE | {None}, "rejected"),
    "revoked": (ACTIVE, "revoked"),
}


def instant(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


# 本机没有安装可选的 RFC 3339 检查器。要求秒和时区。
@FORMATS.checks("date-time", raises=ValueError)
def timestamp(value):
    if not isinstance(value, str):
        return True
    return bool(re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}"
        r"(?:\.[0-9]+)?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])", value
    ) and instant(value))


class TaskLoader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        mapping = super().construct_mapping(node, deep)
        if len(mapping) != len(node.value):
            raise ValueError("重复的 YAML 字段")
        return mapping


# 日期也按 JSON 字符串读取。
TaskLoader.yaml_implicit_resolvers = {
    key: [rule for rule in rules if rule[0] != "tag:yaml.org,2002:timestamp"]
    for key, rules in yaml.SafeLoader.yaml_implicit_resolvers.items()
}


def check_history(task):
    draft = task["deliverable"]
    assistant = task["delegation_mode"] == "assistant"
    executor = task["role"]["executor"]
    owner = task["handoff"]["assistant_to" if assistant else "staff_owner"]
    approver = task["approver"]["publish"]
    if not assistant and owner != executor:
        yield "owner@/handoff/staff_owner"
    actors = {"requested_date": executor, "handed_off": executor, "submitted": owner,
              "reminded": executor, "returned": approver, "approved": approver}
    state = last = None
    version = 1
    supplied = handed = False
    until = date.fromisoformat(task["knowledge_version"]["reviewed_until"])
    for i, row in enumerate(task["audit"]):
        path = f"/audit/{i}"
        event, actor = row["event"], row["actor"]
        starts, end = TRANSITIONS[event]
        if state not in starts or row["to"] != end:
            yield f"transition@{path}"
        state = row["to"]
        at = instant(row["at"])
        if last and at < last:
            yield f"order@{path}/at"
        last = at
        if event in ("submitted", "approved") and at.astimezone(BANGKOK).date() > until:
            yield f"expired@{path}/at"
        if event in actors:
            if actor != actors[event]:
                yield f"actor@{path}/actor"
        elif not actor.startswith("bridge_" if event == "date_provided" else "svc_task_"):
            yield f"actor@{path}/actor"
        if row["version"] != version:
            yield f"version@{path}/version"
        if event == "date_provided":
            supplied = True
        elif event == "handed_off":
            if not assistant or handed:
                yield f"handoff@{path}"
            handed = True
        elif event == "submitted" and assistant and not handed:
            yield f"handoff@{path}"
        elif event == "reminded" and assistant:
            yield f"mode@{path}"
        elif event == "returned":
            version += 1
            handed = False
        elif event == "approved" and row.get("purpose") != draft["purpose"]:
            yield f"purpose@{path}/purpose"

    if state != task["state"]:
        yield "final@/state"
    if supplied != (task["event_date"] is not None):
        yield "facts@/event_date"
    if version != draft["version"]:
        yield "version@/deliverable/version"
    if version - 1 != draft["rework_count"]:
        yield "returns@/deliverable/rework_count"
    if "copy" in draft and len(draft["copy"]) != draft["variants"]:
        yield "variants@/deliverable/copy"
    if state in ("approved", "awaiting_approval") or handed:
        refs = draft["references"]
        if task["knowledge_version"]["profile"] not in refs:
            yield "profile@/deliverable/references"
        if draft["image"] == "draft" and not any(
            ref.startswith("photo:") and ref in task["source"]["inputs"] for ref in refs
        ):
            yield "photo@/deliverable/references"
        if handed and (draft["image"] == "pending" or not draft.get("copy") or not draft.get("checks")):
            yield "incomplete@/deliverable"


def check_calls(task):
    budget = task["budget"]
    calls = task["model_calls"]
    version = task["deliverable"]["version"]
    requests, records, completed = set(), set(), set()
    total = Decimal(0)
    for i, call in enumerate(calls):
        path = f"/model_calls/{i}"
        for key, seen in (("request_id", requests), ("idoris_record_id", records)):
            value = call[key]
            if value is not None:
                if value in seen:
                    yield f"duplicate@{path}/{key}"
                seen.add(value)
        if task["event_date"] is None or call["version"] > version:
            yield f"call_version@{path}/version"
        if call["status"] == "completed":
            completed.add(call["version"])
            amount = Decimal(str(call["cost"]["amount"]))
            if amount.as_tuple().exponent < -2:
                yield f"precision@{path}/cost/amount"
            total += amount
        elif call["version"] != version or task["state"] not in ("drafting", "revoked"):
            yield f"in_flight@{path}/status"

    for row in task["audit"]:
        if row["event"] in ("submitted", "handed_off") and row["version"] not in completed:
            yield "receipt@/model_calls"
            break
    if task["processing_location"]["attested"] != ("loopback" if completed else None):
        yield "attestation@/processing_location/attested"
    cap, spent = (Decimal(str(budget[k])) for k in ("cap", "spent"))
    if min(cap.as_tuple().exponent, spent.as_tuple().exponent) < -2:
        yield "precision@/budget"
    if spent != total:
        yield "sum@/budget/spent"
    if spent > cap:
        yield "cap@/budget/cap"


def errors(validator, task):
    structural = list(validator.iter_errors(task))
    if structural:
        for error in structural:
            path = list(error.absolute_path)
            if error.validator == "required":
                missing = set(error.validator_value) - error.instance.keys()
                if len(missing) == 1:
                    path.extend(missing)
            yield f"{error.validator}@/" + "/".join(map(str, path))
        return
    source = task["source"]
    key = ":".join(source[k] for k in ("channel", "binding_id", "platform_event_id"))
    if task["idempotency_key"] != key:
        yield "identity@/idempotency_key"
    yield from check_history(task)
    yield from check_calls(task)


def main():
    schema = json.loads((ROOT / "task.schema.json").read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    validator = Draft202012Validator(schema, format_checker=FORMATS)
    expected = {f"{result}.{mode}.yaml": (state, mode)
                for result, state in RESULTS.items() for mode in ("assistant", "staff")}
    examples = sorted((ROOT / "examples").glob("*.yaml"))
    invalid = sorted((ROOT / "invalid").glob("*.yaml"))
    failures = []
    if {p.name for p in examples} != set(expected):
        failures.append("examples 文件清单不符 " + str(sorted(set(expected) ^ {p.name for p in examples})))
    if len(invalid) < 8:
        failures.append("反例少于 8 个")
    for path in examples + invalid:
        try:
            raw = path.read_text(encoding="utf-8")
            task = yaml.load(raw, Loader=TaskLoader)
            json.dumps(task, allow_nan=False)
            actual = list(errors(validator, task))
            want = []
            if path.parent.name == "invalid":
                header = re.match(r"^# 预期 (\S+) .+", raw)
                if not header:
                    raise ValueError("缺少预期规则或说明")
                want = [header[1]]
            elif not actual and (task["state"], task["delegation_mode"]) != expected.get(path.name):
                raise ValueError("结果或委托模式与文件名不符")
            if actual != want:
                failures.append(f"{path.name} 预期 {want}，实际 {actual}")
        except (yaml.YAMLError, ValueError, TypeError) as exc:
            failures.append(f"{path.name} {exc}")
    if failures:
        print("\n".join(failures), file=sys.stderr)
        return 1
    print("任务单 estaff.task/0.1 通过 Draft 2020-12 自检")
    print(f"正例 {len(examples)}/{len(examples)} 通过结构与跨字段校验")
    print(f"反例 {len(invalid)}/{len(invalid)} 均只命中预期约束")
    return 0


if __name__ == "__main__":
    sys.exit(main())
