import { speech } from "./speech";
export default speech("preserve-ordinal-prose", [
  "First place went to Jo and second place went to Ana.",
  "First time here.",
  "First impressions matter when buying a second home.",
].map(text => [text, text]));
