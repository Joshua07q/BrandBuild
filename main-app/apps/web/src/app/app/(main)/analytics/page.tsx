import type { Metadata } from "next";
import { AnalyticsScreen } from "@/components/analytics/AnalyticsScreen";

export const metadata: Metadata = { title: "Analytics · Brandbuild" };

export default function AnalyticsPage() {
  return <AnalyticsScreen />;
}
