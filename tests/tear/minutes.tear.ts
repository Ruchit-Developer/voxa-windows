import { minutes } from "./minutes";
export default minutes("meeting-deduplication", [
  ["Planning. PLANNING. Planning.", "Highlights\n• Planning."],
  ["We agreed to wait. We agreed to wait.", "Decisions\n• We agreed to wait."],
  ["I'll call. I’ll write.", "Follow-ups\n• I'll call.\n• I’ll write."],
]);
