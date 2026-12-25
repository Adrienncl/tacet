import { useCallback, useEffect, useState } from "react";
import { Pencil, Plus, RefreshCw, Trash2, UserPlus, Users, X } from "lucide-react";
import type { DriverInfo, GeneralistPreset, TeammateProfile } from "../types";
import { api } from "../lib/tauri";
import { AgentModelSelector } from "./AgentModelSelector";
import {
  Badge,
  Button,
  Card,
  EmptyState,
  Input,
  SectionHeading,
  Select,
  Textarea,
} from "./ui";

const ROLE_OPTIONS = [
  { value: "research", label: "Recherche" },
  { value: "inbox", label: "Tri d'inbox" },
  { value: "monitor", label: "Veille" },
  { value: "synthesis", label: "Synthèse" },
  { value: "ops", label: "Opérations" },
  { value: "generalist", label: "Généraliste" },
  { value: "dev", label: "Développeur (Mode Développeur)" },
  { value: "reviewer", label: "Relecteur (Mode Développeur)" },
];

const DRIVER_OPTIONS = ["opencode", "agy", "claude", "codex", "api"];

interface TeammatesPanelProps {
  open: boolean;
  drivers?: DriverInfo[];
  onClose: () => void;
  onChanged: () => Promise<void> | void;
}

interface FormState {
  name: string;
  role: string;
  driver: string;
  model: string;
  description: string;
  memoryScope: string;
  allowedTools: string;
  quotaBudget: string;
  permissionsJson: string;
}

const EMPTY_FORM: FormState = {
  name: "",
  role: "research",
  driver: "opencode",
  model: "",
  description: "",
  memoryScope: "",
  allowedTools: "read_file, search_text",
  quotaBudget: "",
  permissionsJson: "",
};

function formFromProfile(profile: TeammateProfile): FormState {
  return {
    name: profile.name,
    role: profile.role,
    driver: profile.driver,
    model: profile.model ?? "",
    description: profile.description ?? "",
    memoryScope: profile.memory_scope ?? "",
    allowedTools: (profile.allowed_tools ?? []).join(", "),
    quotaBudget:
      profile.quota_budget != null ? String(profile.quota_budget) : "",
    permissionsJson: profile.permissions
      ? JSON.stringify(profile.permissions, null, 2)
      : "",
  };
}

export function TeammatesPanel({
  open,
  drivers = [],
  onClose,
  onChanged,
}: TeammatesPanelProps) {
  const [profiles, setProfiles] = useState<TeammateProfile[]>([]);
  const [presets, setPresets] = useState<GeneralistPreset[]>([]);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [editingName, setEditingName] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [agentsRes, presetsRes] = await Promise.all([
        api.fetchAgents(),
        api.fetchAgentPresets(),
      ]);
      setProfiles(
        Array.isArray(agentsRes.agents)
          ? (agentsRes.agents as TeammateProfile[])
          : [],
      );
      setPresets(
        Array.isArray(presetsRes.presets)
          ? (presetsRes.presets as GeneralistPreset[])
          : [],
      );
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (open) {
      void load();
    }
  }, [open, load]);

  if (!open) return null;

  const update = (field: keyof FormState, value: string) => {
    setForm((prev) => ({ ...prev, [field]: value }));
  };

  const resetForm = () => {
    setForm(EMPTY_FORM);
    setEditingName(null);
    setError(null);
  };

  const applyPreset = (preset: GeneralistPreset) => {
    setForm((prev) => ({
      ...prev,
      role: preset.role,
      description: preset.description,
      memoryScope: preset.memory_scope,
      allowedTools: preset.allowed_tools.join(", "),
      name: prev.name || `${preset.role}-teammate`,
    }));
    setEditingName(null);
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    const name = form.name.trim();
    if (!name) {
      setError("Le nom du coéquipier est requis.");
      return;
    }
    const payload: Record<string, unknown> = {
      name,
      role: form.role,
      driver: form.driver,
    };
    if (form.model.trim()) payload.model = form.model.trim();
    if (form.description.trim()) payload.description = form.description.trim();
    if (form.memoryScope.trim()) {
      payload.memory_scope = form.memoryScope.trim();
    }
    const tools = form.allowedTools
      .split(",")
      .map((tool) => tool.trim())
      .filter(Boolean);
    if (tools.length > 0) payload.allowed_tools = tools;
    if (form.quotaBudget.trim()) {
      const budget = Number.parseInt(form.quotaBudget, 10);
      if (!Number.isFinite(budget) || budget < 0) {
        setError("Le budget quota doit être un entier positif.");
        return;
      }
      payload.quota_budget = budget;
    }
    if (form.permissionsJson.trim()) {
      try {
        const parsed = JSON.parse(form.permissionsJson) as Record<
          string,
          unknown
        >;
        if (
          !parsed ||
          typeof parsed !== "object" ||
          Array.isArray(parsed)
        ) {
          throw new Error("objet JSON attendu");
        }
        payload.permissions = parsed;
      } catch (err) {
        setError(`Permissions JSON invalides : ${String(err)}`);
        return;
      }
    }
    setSaving(true);
    try {
      if (editingName) {
        await api.updateAgent(editingName, payload);
      } else {
        await api.createAgent(payload);
      }
      resetForm();
      await load();
      await onChanged();
    } catch (err) {
      setError(String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleEdit = (profile: TeammateProfile) => {
    setEditingName(profile.name);
    setForm(formFromProfile(profile));
    setError(null);
  };

  const handleDelete = async (name: string) => {
    if (!window.confirm(`Supprimer le coéquipier « ${name} » ?`)) return;
    setDeleting(name);
    setError(null);
    try {
      await api.deleteAgent(name);
      if (editingName === name) resetForm();
      await load();
      await onChanged();
    } catch (err) {
      setError(String(err));
    } finally {
      setDeleting(null);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center overflow-y-auto bg-black/45 p-4 sm:p-8"
      role="dialog"
      aria-modal="true"
      aria-label="Mes Agents"
    >
      <div className="w-full max-w-3xl rounded-2xl border border-border bg-canvas p-5 shadow-xl sm:p-6">
        <div className="mb-4 flex items-start justify-between gap-3">
          <div>
            <div className="flex items-center gap-2">
              <Users className="h-4 w-4 text-accent" />
              <h2 className="text-base font-semibold text-ink">
                Mes Agents
              </h2>
            </div>
            <p className="mt-1 text-xs leading-relaxed text-ink-secondary">
              Créez des coéquipiers du quotidien (recherche, tri d'inbox, veille,
              synthèse, opérations) avec mémoire et permissions dédiées. Mentionnez-les
              avec <span className="font-mono text-ink">@nom</span> dans une discussion
              pour leur déléguer un message.
            </p>
          </div>
          <div className="flex items-center gap-2">
            <Button
              variant="secondary"
              size="xs"
              onClick={() => void load()}
              loading={loading}
            >
              {!loading && <RefreshCw className="h-3.5 w-3.5" />}
              Actualiser
            </Button>
            <Button variant="secondary" size="xs" onClick={onClose}>
              <X className="h-3.5 w-3.5" />
              Fermer
            </Button>
          </div>
        </div>

        {error && (
          <div className="mb-4 rounded-xl border border-danger-border bg-danger-soft px-3.5 py-2.5 text-xs text-danger">
            {error}
          </div>
        )}

        {presets.length > 0 && (
          <Card tone="subtle" padding="sm" className="mb-4 space-y-2.5">
            <SectionHeading
              icon={<UserPlus className="h-4 w-4" />}
              title="Modèles prêts à l'emploi"
              description="Cliquez sur un modèle pour préremplir le formulaire."
            />
            <div className="flex flex-wrap gap-2">
              {presets.map((preset) => (
                <button
                  key={preset.role}
                  type="button"
                  onClick={() => applyPreset(preset)}
                  title={preset.description}
                  className="rounded-xl border border-border bg-surface-2 px-3 py-1.5 text-left text-xs text-ink transition-colors hover:border-accent-border hover:bg-surface-3"
                >
                  <span className="font-medium">{preset.label}</span>
                  <span className="ml-1.5 font-mono text-[10px] text-ink-muted">
                    {preset.role}
                  </span>
                </button>
              ))}
            </div>
          </Card>
        )}

        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          <Card padding="sm" className="space-y-3">
            <SectionHeading
              icon={editingName ? <Pencil className="h-4 w-4" /> : <Plus className="h-4 w-4" />}
              title={editingName ? `Modifier ${editingName}` : "Nouveau coéquipier"}
            />
            <form onSubmit={(e) => void handleSave(e)} className="space-y-2.5">
              <label className="block text-xs font-medium text-ink-secondary">
                Nom
                <Input
                  value={form.name}
                  onChange={(e) => update("name", e.target.value)}
                  placeholder="ex. research-inbox"
                  disabled={editingName !== null}
                  className="mt-1 w-full"
                />
              </label>
              <div className="grid grid-cols-2 gap-2">
                <label className="block text-xs font-medium text-ink-secondary">
                  Rôle
                  <Select
                    value={form.role}
                    onChange={(e) => update("role", e.target.value)}
                    className="mt-1 w-full"
                  >
                    {ROLE_OPTIONS.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </Select>
                </label>
                <label className="block text-xs font-medium text-ink-secondary">
                  Driver
                  <Select
                    value={form.driver}
                    onChange={(e) => update("driver", e.target.value)}
                    className="mt-1 w-full"
                  >
                    {DRIVER_OPTIONS.map((driver) => (
                      <option key={driver} value={driver}>
                        {driver}
                      </option>
                    ))}
                  </Select>
                </label>
              </div>
              <div className="grid grid-cols-2 gap-2">
                <label className="block text-xs font-medium text-ink-secondary">
                  Modèle
                  <div className="mt-1">
                    <AgentModelSelector
                      id="teammate-model-select"
                      driver={form.driver}
                      drivers={drivers}
                      value={form.model.trim() || null}
                      onChange={(next) => update("model", next ?? "")}
                      ariaLabel="Modèle du coéquipier"
                    />
                  </div>
                </label>
                <label className="block text-xs font-medium text-ink-secondary">
                  Mémoire dédiée
                  <Input
                    value={form.memoryScope}
                    onChange={(e) => update("memoryScope", e.target.value)}
                    placeholder="ex. research-memory"
                    className="mt-1 w-full"
                  />
                </label>
              </div>
              <label className="block text-xs font-medium text-ink-secondary">
                Description
                <Input
                  value={form.description}
                  onChange={(e) => update("description", e.target.value)}
                  placeholder="Spécialité du coéquipier"
                  className="mt-1 w-full"
                />
              </label>
              <label className="block text-xs font-medium text-ink-secondary">
                Outils autorisés (séparés par des virgules)
                <Input
                  value={form.allowedTools}
                  onChange={(e) => update("allowedTools", e.target.value)}
                  placeholder="read_file, search_text, http_fetch"
                  className="mt-1 w-full"
                />
              </label>
              <label className="block text-xs font-medium text-ink-secondary">
                Budget quota (optionnel)
                <Input
                  type="number"
                  min={0}
                  value={form.quotaBudget}
                  onChange={(e) => update("quotaBudget", e.target.value)}
                  placeholder="ex. 20"
                  className="mt-1 w-full"
                />
              </label>
              <label className="block text-xs font-medium text-ink-secondary">
                Permissions scoped JSON (optionnel)
                <Textarea
                  rows={4}
                  value={form.permissionsJson}
                  onChange={(e) => update("permissionsJson", e.target.value)}
                  placeholder={'{"allow":[{"tool":"read_file"}],"deny":[{"tool":"run_shell"}]}'}
                  spellCheck={false}
                  className="mt-1 w-full font-mono text-[11px]"
                />
              </label>
              <div className="flex flex-wrap items-center justify-end gap-2 pt-1">
                {editingName && (
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={resetForm}
                  >
                    Annuler
                  </Button>
                )}
                <Button
                  type="submit"
                  variant="primary"
                  size="sm"
                  loading={saving}
                >
                  {editingName ? "Enregistrer" : "Créer le coéquipier"}
                </Button>
              </div>
            </form>
          </Card>

          <Card padding="sm" className="space-y-3">
            <SectionHeading
              icon={<Users className="h-4 w-4" />}
              title="Coéquipiers configurés"
              description={`${profiles.length} profil(s) configuré(s)`}
            />
            {profiles.length === 0 ? (
              <EmptyState
                compact
                icon={<Users className="h-4 w-4" />}
                title="Aucun coéquipier"
                description="Créez un coéquipier généraliste ou utilisez un modèle ci-dessus."
              />
            ) : (
              <div className="space-y-2">
                {profiles.map((profile) => (
                  <div
                    key={profile.name}
                    className="rounded-xl border border-border-subtle bg-canvas/75 p-3"
                  >
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="truncate text-sm font-medium text-ink">
                            {profile.name}
                          </span>
                          <Badge tone="neutral">{profile.role}</Badge>
                        </div>
                        <div className="mt-1 truncate font-mono text-[11px] text-ink-muted">
                          {profile.driver}
                          {profile.model ? ` · ${profile.model}` : ""}
                          {profile.memory_scope
                            ? ` · mémoire: ${profile.memory_scope}`
                            : ""}
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => handleEdit(profile)}
                        >
                          <Pencil className="h-3 w-3" />
                          Modifier
                        </Button>
                        <Button
                          variant="secondary"
                          size="xs"
                          loading={deleting === profile.name}
                          onClick={() => void handleDelete(profile.name)}
                          className="hover:border-danger-border hover:bg-danger-soft hover:text-danger"
                        >
                          {deleting !== profile.name && (
                            <Trash2 className="h-3 w-3" />
                          )}
                          Supprimer
                        </Button>
                      </div>
                    </div>
                    {profile.description && (
                      <p className="mt-1.5 text-xs leading-relaxed text-ink-secondary">
                        {profile.description}
                      </p>
                    )}
                  </div>
                ))}
              </div>
            )}
          </Card>
        </div>
      </div>
    </div>
  );
}
