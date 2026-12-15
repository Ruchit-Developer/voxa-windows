import { activity } from "./activity";
// Skip sections that enumerate devices, login items and running apps.
export default activity("one-selected-page", [1,2,3,4,5,7,8,9,10], (s, page) => s.activityNavigate(page));
