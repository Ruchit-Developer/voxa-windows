import { choice, expect, host, test } from "@anomaly/tear/mbt";
import { symbols } from "./meeting-controls";

type Action = { op: "mic-failed" | "cancelled" | "worker-failed" };
const micError = "Microphone unavailable";
const meeting = host<typeof symbols, Action, null, { busy: boolean; message: string }>({
  open() { symbols.tearOpenMeeting(); return symbols; },
  act(app, { op }) {
    const message = op === "mic-failed" ? micError : op === "cancelled" ? "Cancelled" : "Verify speech model";
    app.meeting_update(op === "mic-failed" ? 4 : -1, Buffer.from(message + "\0"));
    return null;
  },
  observe: app => ({ busy: app.tearMeetingBusy(), message: app.tearMeetingStatus().toString() }),
});

export default test<Action, undefined, { meeting: typeof meeting }>({
  id: "meeting-startup-errors", maxSteps: 2, hosts: { meeting },
  choices(w) {
    if (!w.snapshots.meeting.busy) return [];
    // The worker reports Cancelled after start_audio fails and closes the sink.
    return w.step === 1 ? [choice<Action>({ op: "mic-failed" }), choice<Action>({ op: "worker-failed" })]
      : [choice<Action>({ op: "cancelled" })];
  },
  act(w, a) { w.hosts.meeting.send(a); },
  reply(w, { action }) {
    if (action.op === "cancelled") expect(w.snapshots.meeting.message, "keep-mic-error").toEqual(micError);
  },
});
