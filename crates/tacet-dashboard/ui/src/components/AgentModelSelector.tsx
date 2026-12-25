import { useEffect, useState } from "react";
import type { DriverInfo } from "../types";
import {
  AGENT_CUSTOM_MODEL_VALUE,
  AGENT_INHERIT_MODEL_VALUE,
  findDriverByKind,
  inheritModelLabel,
  providerModels,
  validateAgentModel,
} from "../lib/modelCatalog";
import { Button, Input } from "./ui";

interface AgentModelSelectorProps {
  id?: string;
  driver: string;
  drivers: DriverInfo[];
  /** Explicit agent model, or null/empty when inheriting provider default. */
  value: string | null;
  onChange: (model: string | null) => Promise<void> | void;
  disabled?: boolean;
  ariaLabel?: string;
}

export function AgentModelSelector({
  id = "agent-model-select",
  driver,
  drivers,
  value,
  onChange,
  disabled = false,
  ariaLabel,
}: AgentModelSelectorProps) {
  const normalizedDriver = driver.trim().toLowerCase() || "opencode";
  const driverInfo = findDriverByKind(normalizedDriver, drivers);
  const models = providerModels(driverInfo, normalizedDriver);
  const modelsKey = models.join("|");
  const explicit = value?.trim() ?? "";
  const knownModel = explicit.length > 0 && models.includes(explicit);
  const initialSelected = !explicit
    ? AGENT_INHERIT_MODEL_VALUE
    : knownModel
      ? explicit
      : AGENT_CUSTOM_MODEL_VALUE;
  const [selected, setSelected] = useState(initialSelected);
  const [customModel, setCustomModel] = useState(
    explicit && !knownModel ? explicit : "",
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const nextModels = modelsKey ? modelsKey.split("|") : [];
    const isKnown = explicit.length > 0 && nextModels.includes(explicit);
    setSelected(
      !explicit
        ? AGENT_INHERIT_MODEL_VALUE
        : isKnown
          ? explicit
          : AGENT_CUSTOM_MODEL_VALUE,
    );
    setCustomModel(explicit && !isKnown ? explicit : "");
    setError(null);
  }, [explicit, normalizedDriver, modelsKey]);

  const apply = async (nextModel: string | null) => {
    const validationError = validateAgentModel(normalizedDriver, nextModel);
    if (validationError) {
      setError(validationError);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onChange(nextModel);
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSelect = (next: string) => {
    setSelected(next);
    setError(null);
    if (next === AGENT_CUSTOM_MODEL_VALUE) return;
    void apply(next === AGENT_INHERIT_MODEL_VALUE ? null : next);
  };

  const customValue = customModel.trim();
  const customDirty =
    selected === AGENT_CUSTOM_MODEL_VALUE &&
    customValue.length > 0 &&
    customValue !== explicit;

  return (
    <div className="space-y-1.5">
      <select
        id={id}
        aria-label={ariaLabel}
        value={selected}
        onChange={(event) => handleSelect(event.target.value)}
        disabled={disabled || busy}
        className="h-8 w-full rounded-lg border border-border bg-canvas px-2 text-[11px] text-ink outline-none focus:border-accent disabled:opacity-60"
      >
        <option value={AGENT_INHERIT_MODEL_VALUE}>
          {inheritModelLabel(driverInfo)}
        </option>
        {models.map((model) => (
          <option key={model} value={model}>
            {model}
          </option>
        ))}
        <option value={AGENT_CUSTOM_MODEL_VALUE}>Autre modèle…</option>
      </select>
      {selected === AGENT_CUSTOM_MODEL_VALUE && (
        <div className="flex gap-1.5">
          <Input
            type="text"
            value={customModel}
            onChange={(event) => setCustomModel(event.target.value)}
            placeholder="ex. claude-sonnet-4-5"
            aria-label="Modèle personnalisé"
            disabled={disabled || busy}
            className="h-8 min-w-0 flex-1 font-mono text-[11px]"
          />
          <Button
            type="button"
            variant="secondary"
            size="xs"
            loading={busy}
            disabled={!customDirty || disabled || busy}
            onClick={() => {
              if (customValue) void apply(customValue);
            }}
          >
            Enregistrer
          </Button>
        </div>
      )}
      {error && <p className="text-[10px] text-danger">{error}</p>}
    </div>
  );
}
