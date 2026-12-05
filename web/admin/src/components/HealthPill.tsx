import { totals, useGateway } from "../lib/context";

/** Live traffic summary shown in the header and the mobile menu. */
export function HealthPill() {
  const { stats } = useGateway();
  const { requests, errors } = totals(stats);
  let cls = "pill pill-mute";
  let text = "No traffic yet";
  if (requests > 0 && requests < 20) {
    text = `Low traffic · ${requests} requests`;
  } else if (requests >= 20) {
    const rate = errors / requests;
    if (rate === 0) {
      cls = "pill pill-ok";
      text = "Healthy · 100% success";
    } else if (rate < 0.05) {
      cls = "pill pill-warn";
      text = `Degraded · ${(rate * 100).toFixed(1)}% errors`;
    } else {
      cls = "pill pill-bad";
      text = `Failing · ${(rate * 100).toFixed(1)}% errors`;
    }
  }
  return <span class={cls}>{text}</span>;
}