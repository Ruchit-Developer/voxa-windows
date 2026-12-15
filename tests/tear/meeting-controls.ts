import { dlopen } from "bun:ffi";

export const { symbols } = dlopen(`${import.meta.dir}/../../target/tear.dylib`, {
  tearStoppingMeeting: { args: [], returns: "bool" },
  tearMeetingBusy: { args: [], returns: "bool" },
  tearMacAudioStopped: { args: [], returns: "void" },
  tearStopMeeting: { args: [], returns: "void" },
  tearOpenMeeting: { args: [], returns: "void" },
  meeting_update: { args: ["i32", "cstring"], returns: "void" },
  tearMeetingStatus: { args: [], returns: "cstring" },
});
