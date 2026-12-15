import { activity } from "./activity";
const notes = (name: string) => `Decisions\n\nTranscript\n01:01  ${name}  ·  Done.\n\n01:02  Fine.`;
export default activity("rename-export-only", [0,1], (s, rename) =>
  s.activityMeeting(0, rename).toString() === notes(rename ? "Sam" : "Speaker 1") + "|" + notes("Speaker 1"));
