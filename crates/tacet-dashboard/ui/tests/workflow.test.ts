import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  computeTurnProgress,
  deriveWorkflowSteps,
  isTerminalTaskStatus,
} from "../src/lib/workflow.ts";

describe("workflow helpers", () => {
  it("hides the stepper when nothing is running", () => {
    assert.equal(
      deriveWorkflowSteps({
        sending: false,
        eventTypes: [],
        pendingApprovals: 0,
        activeTaskCount: 0,
      }),
      null,
    );
  });

  it("marks the approval stage active while a human decision is pending", () => {
    const steps = deriveWorkflowSteps({
      sending: false,
      eventTypes: [],
      pendingApprovals: 1,
      activeTaskCount: 0,
    });
    assert.deepEqual(
      steps?.map((step) => `${step.label}:${step.state}`),
      [
        "Recherche:done",
        "Rédaction:done",
        "Vérification:done",
        "Validation:active",
      ],
    );
  });

  it("advances from research to drafting once tool events arrive", () => {
    const waiting = deriveWorkflowSteps({
      sending: true,
      eventTypes: ["turn_started"],
      pendingApprovals: 0,
      activeTaskCount: 0,
    });
    assert.equal(waiting?.[0]?.state, "active");
    assert.equal(waiting?.[1]?.state, "pending");

    const drafting = deriveWorkflowSteps({
      sending: true,
      eventTypes: ["turn_started", "tool_started"],
      pendingApprovals: 0,
      activeTaskCount: 0,
    });
    assert.equal(drafting?.[0]?.state, "done");
    assert.equal(drafting?.[1]?.state, "active");
  });

  it("clamps progress and recognizes terminal task statuses", () => {
    assert.equal(computeTurnProgress(-2), 15);
    assert.equal(computeTurnProgress(2), 45);
    assert.equal(computeTurnProgress(20), 90);
    assert.equal(isTerminalTaskStatus("success"), true);
    assert.equal(isTerminalTaskStatus("running"), false);
    assert.equal(isTerminalTaskStatus(undefined), false);
  });
});
