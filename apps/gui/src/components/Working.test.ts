import { describe, expect, it } from "vitest";
import { activityLabel, elapsedText, quietText } from "./Working";
import type { Entry } from "../types";

const user = (text: string): Entry => ({ id: "u", role: "user", text });
const assistant = (text: string): Entry => ({ id: "a", role: "assistant", text });
const tool = (name: string, summary: string, state: "running" | "done"): Entry => ({
  id: "t",
  role: "tool",
  name,
  summary,
  output: null,
  isError: false,
  state,
});

describe("activityLabel", () => {
  it("names the tool that is running", () => {
    expect(activityLabel([user("go"), tool("bash", "Run: cargo test", "running")])).toBe(
      "Run: cargo test",
    );
  });

  it("falls back to the tool name when there is no summary", () => {
    expect(activityLabel([tool("read_file", "", "running")])).toBe("read_file");
  });

  it("says it is thinking once the last tool has finished", () => {
    expect(activityLabel([tool("read_file", "Read a.rs", "done")])).toBe("Thinking");
  });

  it("says it is writing while the reply is being produced", () => {
    // The gap this component exists to cover: the old indicator disappeared
    // here, so a model that replied and then kept working looked hung.
    expect(activityLabel([user("go"), assistant("Here is what I foun")])).toBe("Writing");
  });

  it("says it is thinking right after the user sends, before anything happens", () => {
    expect(activityLabel([user("go")])).toBe("Thinking");
  });

  it("does not crash on an empty transcript", () => {
    expect(activityLabel([])).toBe("Thinking");
  });

  it("reads the most recent entry, not the first", () => {
    const entries = [
      user("go"),
      tool("read_file", "Read a.rs", "done"),
      tool("bash", "Run: pytest", "running"),
    ];
    expect(activityLabel(entries)).toBe("Run: pytest");
  });
});

describe("elapsedText", () => {
  it("counts in seconds while that is readable", () => {
    expect(elapsedText(0)).toBe("0s");
    expect(elapsedText(7)).toBe("7s");
    expect(elapsedText(59)).toBe("59s");
  });

  it("switches to minutes and pads the seconds", () => {
    expect(elapsedText(60)).toBe("1m 00s");
    expect(elapsedText(65)).toBe("1m 05s");
    expect(elapsedText(611)).toBe("10m 11s");
  });
});

describe("quietText", () => {
  it("says nothing while silence is ordinary", () => {
    // A pause between tool calls is not news.
    expect(quietText(0)).toBeNull();
    expect(quietText(19)).toBeNull();
  });

  it("reports a silence once it is long enough to question", () => {
    expect(quietText(20)).toBe("nothing received for 20s");
    expect(quietText(185)).toBe("nothing received for 3m 05s");
  });

  it("reports the silence that the real bug produced", () => {
    // The app sat on one request for 57 minutes saying it was working.
    expect(quietText(57 * 60)).toBe("nothing received for 57m 00s");
  });
});
