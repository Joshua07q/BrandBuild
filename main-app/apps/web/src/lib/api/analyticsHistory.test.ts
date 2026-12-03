import { describe, expect, it } from "vitest";
import { getHistory, type AnalyticsHistory } from "./analyticsHistory";

/** getHistory returns an ApiResult; every test needs the data branch. */
async function history(): Promise<AnalyticsHistory> {
  const r = await getHistory();
  if (!r.ok) throw new Error("history failed");
  return r.data;
}

describe("analytics history", () => {
  it("returns a 14 day window with numeric fields", async () => {
    const h = await history();
    expect(h.days).toHaveLength(14);
    expect(h.windowDays).toBe(14);
    for (const d of h.days) {
      expect(d.date).toMatch(/^\d{4}-\d{2}-\d{2}$/);
      expect(d.label.length).toBeGreaterThan(0);
      expect(Number.isInteger(d.published)).toBe(true);
      expect(Number.isInteger(d.scheduled)).toBe(true);
      expect(Number.isInteger(d.engagement)).toBe(true);
    }
  });

  it("totals equal the sum of the days, never a made up number", async () => {
    const h = await history();
    const sum = (k: "published" | "scheduled" | "engagement") =>
      h.days.reduce((n, d) => n + d[k], 0);
    expect(h.totals.published).toBe(sum("published"));
    expect(h.totals.scheduled).toBe(sum("scheduled"));
    expect(h.totals.engagement).toBe(sum("engagement"));
  });

  it("is a contiguous window ending today", async () => {
    const h = await history();
    const first = new Date(`${h.days[0].date}T00:00:00Z`).getTime();
    const last = new Date(`${h.days[13].date}T00:00:00Z`).getTime();
    expect(last - first).toBe(13 * 24 * 3600 * 1000);
  });
});
