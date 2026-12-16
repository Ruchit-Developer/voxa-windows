import { minutes } from "./minutes";
export default minutes("follow-up-address", [
  ["Please email jo@example.org.", "Follow-ups\n• Please email jo@example.org."],
  ["I'll email a.b@example.co.uk.", "Follow-ups\n• I'll email a.b@example.co.uk."],
  ["Please call Jo. We agreed to wait.", "Decisions\n• We agreed to wait.\nFollow-ups\n• Please call Jo."],
]);
