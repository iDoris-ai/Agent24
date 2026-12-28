// agent24-sysauth: the system-authentication helper of agent24d (CORE-2 D7,
// MCP-DECISIONS-2026-12-28 §⑤). Started by the daemon only, never by a CLI:
//
//   stdin : one line of JSON, {"nonce":"<hex>","reason":"<the daemon's summary>"}
//   stdout: {"nonce":"<same>","ok":true}        exit 0  — the owner authenticated
//           {"ok":false,"code":<LAError code>}  exit 2  — cancelled (user, system, app)
//                                               exit 3  — authentication failed
//                                               exit 4  — not available (no GUI session,
//                                                         screen locked -1004, no passcode…)
//                                               exit 64 — bad input
//
// Every run uses a fresh LAContext: no earlier success is reused. `reason` is
// shown as given; the system adds the program's name in front of it itself.
//   agent24-sysauth --self-check   prints the version and exits 0 (no dialog).
import Foundation
import LocalAuthentication

let version = "agent24-sysauth 1"

func emit(_ object: [String: Any]) {
  if let data = try? JSONSerialization.data(withJSONObject: object),
    let text = String(data: data, encoding: .utf8)
  {
    print(text)
  }
}

func fail(_ status: Int32, _ code: Int) -> Never {
  emit(["ok": false, "code": code])
  exit(status)
}

if CommandLine.arguments.dropFirst().first == "--self-check" {
  print(version)
  exit(0)
}

guard let line = readLine(strippingNewline: true),
  let object = try? JSONSerialization.jsonObject(with: Data(line.utf8)) as? [String: Any],
  let nonce = object["nonce"] as? String, !nonce.isEmpty,
  let reason = object["reason"] as? String, !reason.isEmpty
else { fail(64, 0) }

let context = LAContext()
var probe: NSError?
guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &probe) else {
  fail(4, probe?.code ?? 0)
}
context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { ok, error in
  if ok {
    emit(["nonce": nonce, "ok": true])
    exit(0)
  }
  let code = (error as NSError?)?.code ?? 0
  switch LAError.Code(rawValue: code) {
  case .userCancel, .systemCancel, .appCancel: fail(2, code)
  case .authenticationFailed: fail(3, code)
  default: fail(4, code)
  }
}
dispatchMain()
