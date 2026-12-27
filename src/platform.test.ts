import { expect, test } from "vitest";
import { keys } from "./platform";

test("shortcuts are named as on this computer", () => {
  expect(keys("⌘K", true)).toBe("⌘K");
  expect(keys("⌘1 to ⌘6", false)).toBe("Ctrl+1 to Ctrl+6");
  expect(keys("⌃⌘S", false)).toBe("Ctrl+B");
  expect(keys("⌘+ and ⌘−", false)).toBe("Ctrl++ and Ctrl+−");
});
