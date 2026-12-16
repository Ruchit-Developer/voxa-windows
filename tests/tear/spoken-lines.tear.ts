import { spoken } from "./spoken";
export default spoken("independent-lines", [
  "first new\nline two", "a question\nmark this", "open\r\nquote here",
].map(text => [text, text]));
