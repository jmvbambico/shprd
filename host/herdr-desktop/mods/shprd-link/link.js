// The terminal link handler: a task id or a task's pull request opens its tab.
// What it matches is `lib/link.js`'s (pure, tested); anything else is passed on.

import { handleClick } from "./lib/link.js";

export async function handleLink(click) {
  return handleClick(click);
}
