import { Card, CardHead, PageHeader } from "../components/ui";
import { ModelApiGuide } from "../components/ApiGuide";

export function DocsView() {
  return (
    <>
      <PageHeader title="Docs" sub="Model names and agent setup" />
      <Card>
        <CardHead title="Model names" sub="Three rules" />
        <div class="grid gap-2 px-[0.9375rem] py-3.5 text-xs text-dim sm:grid-cols-3">
          <div>
            <b class="mono text-fg">{"{provider}/{model}"}</b>
            <div class="mt-0.5">Personal or imported model.</div>
          </div>
          <div>
            <b class="mono text-fg">{"shared/{provider}/{model}"}</b>
            <div class="mt-0.5">Shared mapping; upstream stays hidden.</div>
          </div>
          <div>
            <b class="mono text-fg">automode · cycle</b>
            <div class="mt-0.5">Built-in virtual models.</div>
          </div>
        </div>
      </Card>
      <Card>
        <CardHead title="Agent setup" sub="Pick a protocol, then copy a block" />
        <div class="px-[0.9375rem] py-3.5">
          <ModelApiGuide model="automode" />
        </div>
      </Card>
    </>
  );
}