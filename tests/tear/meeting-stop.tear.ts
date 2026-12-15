import { assert, choice, host, test } from "@anomaly/tear/mbt";
import { symbols } from "./meeting-controls";

type Action = { op: "lose-mac-audio" | "stop" | "no-speech" };
const session = host<typeof symbols, Action, null, string>({
  open() {
    symbols.tearOpenMeeting();
    symbols.meeting_update(1, Buffer.from("Recording\0"));
    return symbols;
  },
  act(app, { op }) {
    if (op === "lose-mac-audio") app.tearMacAudioStopped();
    if (op === "stop") app.tearStopMeeting();
    if (op === "no-speech") app.meeting_update(-1, Buffer.from("No speech detected\0"));
    return null;
  },
  observe: app => app.tearMeetingStatus().toString(),
});

export default test<Action, undefined, { session: typeof session }>({
  id: "meeting-stop", maxSteps: 3, hosts: { session },
  choices(w) {
    if (!w.apps.session.tearMeetingBusy()) return [];
    if (w.step === 1) return [choice<Action>({ op: "lose-mac-audio" }), choice<Action>({ op: "stop" })];
    return [choice<Action>({ op: w.apps.session.tearStoppingMeeting() ? "no-speech" : "stop" })];
  },
  act(w, a) { w.hosts.session.send(a); },
  reply(w, { action }) {
    if (action.op === "no-speech") {
      const status = w.snapshots.session;
      assert(status.includes("No speech detected"), "show-final-error", status);
    }
  },
});
