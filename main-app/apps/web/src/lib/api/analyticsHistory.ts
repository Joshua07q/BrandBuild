import { API_MODE } from "./config";
import { apiFetch } from "./http";
import { read } from "@/lib/mock/store";
import type { ApiResult } from "./types";

export interface HistoryDay {
  date: string;
  label: string;
  published: number;
  scheduled: number;
  engagement: number;
}

export interface AnalyticsHistory {
  windowDays: number;
  days: HistoryDay[];
  totals: { published: number; scheduled: number; engagement: number };
}

/**
 * The daily series behind the analytics chart. In HTTP mode this is the same
 * `daily_series` query the home sparklines use, so the chart cannot disagree
 * with the tiles above it. Days with no posts are real zeros, not gaps.
 */
export async function getHistory(): Promise<ApiResult<AnalyticsHistory>> {
  if (API_MODE === "http") return apiFetch<AnalyticsHistory>("/v1/analytics/history");
  return read((d) => {
    const days: HistoryDay[] = [];
    const today = new Date();
    for (let i = 13; i >= 0; i--) {
      const day = new Date(today);
      day.setDate(today.getDate() - i);
      const iso = day.toISOString().slice(0, 10);
      days.push({
        date: iso,
        label: day.toLocaleDateString("en-US", { weekday: "short" }),
        published: 0,
        scheduled: 0,
        engagement: 0,
      });
    }
    return {
      windowDays: days.length,
      days,
      totals: { published: 0, scheduled: 0, engagement: 0 },
    };
  });
}
