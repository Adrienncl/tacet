import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { mapStreamEventToLiveView } from "../src/lib/httpTransport.ts";
import {
  buildEventNotification,
  maybeShowDesktopNotification,
} from "../src/lib/notifications.ts";

describe("desktop notifications", () => {
  it("formats approval and routine events without leaking raw arguments or secrets", () => {
    const secret = "sk-synthetic-ui-secret-99999";
    const approval = mapStreamEventToLiveView(
      JSON.stringify({
        type: "tool_approval_requested",
        cursor: 4,
        session_id: "sess-1",
        tool_name: "run_shell",
        arguments_json: JSON.stringify({ cmd: `echo ${secret}` }),
      }),
    );
    assert.ok(approval);
    assert.equal(approval.summary, "Outil : run_shell — validation requise");
    assert.ok(!approval.summary.includes(secret));

    const approvalNotif = buildEventNotification(approval);
    assert.ok(approvalNotif);
    assert.equal(approvalNotif.title, "Tacet — Approbation requise");
    assert.ok(!approvalNotif.body.includes(secret));

    const routine = mapStreamEventToLiveView(
      JSON.stringify({
        type: "routine_run_finished",
        cursor: 5,
        session_id: "routine-run-1",
        routine_id: "rtn-1",
        routine_name: "Morning digest",
        run_id: "run-1",
        status: "failed",
        error_code: "approval_expired",
      }),
    );
    assert.ok(routine);
    assert.equal(routine.event_label, "Routine terminée");
    assert.equal(routine.summary, "Morning digest · failed · approval_expired");

    const routineNotif = buildEventNotification(routine);
    assert.ok(routineNotif);
    assert.equal(routineNotif.title, "Tacet — Routine terminée");
    assert.equal(routineNotif.body, "Morning digest · failed · approval_expired");
  });

  it("gates notification delivery on opt-in, permission, and unfocused state", () => {
    const ev = mapStreamEventToLiveView(
      JSON.stringify({
        type: "tool_approval_requested",
        cursor: 9,
        session_id: "s1",
        tool_name: "write_file",
      }),
    )!;
    const sent: Array<{ title: string; body: string; tag: string }> = [];
    const notify = (title: string, init: { body: string; tag: string }) => {
      sent.push({ title, ...init });
    };

    assert.equal(
      maybeShowDesktopNotification(ev, {
        enabled: false,
        permission: "granted",
        unfocused: true,
        notify,
      }),
      false,
    );
    assert.equal(
      maybeShowDesktopNotification(ev, {
        enabled: true,
        permission: "default",
        unfocused: true,
        notify,
      }),
      false,
    );
    assert.equal(
      maybeShowDesktopNotification(ev, {
        enabled: true,
        permission: "granted",
        unfocused: false,
        notify,
      }),
      false,
    );
    assert.equal(
      maybeShowDesktopNotification(ev, {
        enabled: true,
        permission: "granted",
        unfocused: true,
        notify,
      }),
      true,
    );
    assert.equal(sent.length, 1);
    assert.equal(sent[0].title, "Tacet — Approbation requise");
  });
});
