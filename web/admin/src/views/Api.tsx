import { useState } from "preact/hooks";
import { Card, CardHead, PageHeader } from "../components/ui";
import { Snippet } from "../components/ApiGuide";
import { useGateway, useGatewayOrigin } from "../lib/context";
import { PROTOCOLS, curlSample, type Protocol } from "../lib/apiGuide";

export function ApiView() {
  const { navigate } = useGateway();
  const origin = useGatewayOrigin();
  const [model, setModel] = useState("automode");
  const [protocol, setProtocol] = useState<Protocol>("chat");
  const path = PROTOCOLS.find(([key]) => key === protocol)?.[2] ?? "";

  return (
    <>
      <PageHeader title="API" sub="Endpoints and a sample request" />

      <Card>
        <CardHead title="Endpoints" sub="Same host for every protocol" />
        <div class="px-[0.9375rem] py-3.5">
          <Snippet label="Base URL" code={origin} />
          <div class="overflow-x-auto">
            <table class="table mt-3 min-w-[28rem]">
            <tbody>
              {PROTOCOLS.map(([key, label, endpoint]) => (
                <tr key={key}>
                  <td class="w-[13.75rem] font-semibold">{label}</td>
                  <td class="mono text-xs">POST {endpoint}</td>
                </tr>
              ))}
            </tbody>
            </table>
          </div>
          <p class="mt-2 text-[0.6875rem] text-dim">
            Auth: <span class="mono">Authorization: Bearer $GNVIPI_API_KEY</span> or <span class="mono">x-api-key</span>.
          </p>
        </div>
      </Card>

      <Card>
        <CardHead title="Sample" sub="Edit the model, switch protocol" />
        <div class="space-y-3 px-[0.9375rem] py-3.5">
          <input
            class="input mono w-full sm:max-w-[24em]"
            aria-label="Model"
            value={model}
            onInput={(e) => setModel((e.currentTarget as HTMLInputElement).value)}
          />
          <div class="flex flex-wrap gap-1">
            {PROTOCOLS.map(([key, label]) => (
              <button
                key={key}
                type="button"
                class={`btn btn-sm ${protocol === key ? "btn-primary" : ""}`}
                onClick={() => setProtocol(key)}
              >
                {label}
              </button>
            ))}
          </div>
          <Snippet label={`cURL · ${path}`} code={curlSample(protocol, model.trim() || "automode", origin)} />
          <p class="text-[0.6875rem] text-dim">
            Agent configs and model naming:{" "}
            <a href="/docs" onClick={(e) => { e.preventDefault(); navigate("docs"); }}>Docs</a>.
          </p>
        </div>
      </Card>
    </>
  );
}