import { activity } from "./activity";
export default activity("finished-with-warning", [0,1,2], (s, warning) => {
  const message = s.activityMeeting(warning, -1).toString();
  return message.includes("Finished") && !message.includes("Recording") &&
    message.includes(["2 turns", "Mac audio", "Audio interrupted"][warning]);
});
