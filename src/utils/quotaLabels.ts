import { locale, t } from "../i18n";
import type { AnthropicQuotaWindowState, CodexQuotaWindowState } from "./providerQuota";

export function formatAnthropicQuotaWindowLabel(window: AnthropicQuotaWindowState): string {
  switch (window.limitId) {
    case "five_hour":
      return t("settings.anthropic.quotaFiveHour");
    case "seven_day":
      return t("settings.anthropic.quotaWeeklyAll");
    case "seven_day_sonnet":
      return t("settings.anthropic.quotaSonnetOnly");
    case "seven_day_opus":
      return t("settings.anthropic.quotaOpusOnly");
    case "seven_day_oauth_apps":
      return t("settings.anthropic.quotaOauthApps");
    case "extra_usage":
      return t("settings.anthropic.quotaExtraUsage");
    default:
      if (window.limitId.startsWith("weekly_scoped") && window.limitName) {
        return t("settings.anthropic.quotaWeeklyModel", window.limitName);
      }
      return window.limitId;
  }
}

export function formatQuotaWindowLabel(window: CodexQuotaWindowState): string {
  const minutes = window.windowMinutes;
  let label: string;
  if (!minutes || minutes <= 0) {
    label = window.windowType === "primary"
      ? t("settings.codex.quotaWindowPrimary")
      : t("settings.codex.quotaWindowSecondary");
  } else if (minutes % 10080 === 0) {
    label = t("settings.codex.quotaWindowWeeks", minutes / 10080);
  } else if (minutes % 1440 === 0) {
    label = t("settings.codex.quotaWindowDays", minutes / 1440);
  } else if (minutes % 60 === 0) {
    label = t("settings.codex.quotaWindowHours", minutes / 60);
  } else {
    label = t("settings.codex.quotaWindowMinutes", minutes);
  }

  if (window.limitId !== "codex") {
    return `${window.limitName || window.limitId} ${label}`;
  }
  return label;
}

export function formatQuotaReset(resetsAt: number | null): string {
  if (!resetsAt) return "";
  const date = new Date(resetsAt * 1000);
  if (Number.isNaN(date.getTime())) return "";
  const dateLocale = locale.value === "zh" ? "zh-CN" : "en-US";
  const dateLabel = date.toLocaleDateString(dateLocale, {
    month: "2-digit",
    day: "2-digit",
  });
  const timeLabel = date.toLocaleTimeString(dateLocale, {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
  return `${dateLabel} ${timeLabel}`;
}
