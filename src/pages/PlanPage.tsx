import { useEffect, useMemo, useState } from "react";
import ErrorBanner from "../components/ErrorBanner";
import Markdown from "../components/Markdown";
import { api, IpcError, toIpcError } from "../lib/ipc";
import type {
  ChatEvent,
  DocumentRow,
  ProjectRow,
  ProposalTemplate,
  TemplateAnswer,
  TemplateField,
  TimelineStage,
} from "../types";
import { useProviders } from "../stores/providers";
import researchProposalJson from "../templates/research_proposal.json";
import technicalSolutionJson from "../templates/technical_solution.json";
import productPlanJson from "../templates/product_plan.json";

const TEMPLATES = [researchProposalJson, technicalSolutionJson, productPlanJson].map(
  (value) => value as unknown as ProposalTemplate,
);

const STEPS: { title: string; keys: string[] }[] = [
  { title: "定位", keys: ["title", "summary"] },
  { title: "问题与现状", keys: ["problem", "status"] },
  { title: "假设与机制", keys: ["hypothesis", "mechanism"] },
  { title: "验证与风险", keys: ["validation", "risk"] },
  { title: "资源与时间线", keys: ["resources", "timeline"] },
  { title: "参考", keys: ["references"] },
];

function emptyAnswerFrom(template: ProposalTemplate): TemplateAnswer {
  return JSON.parse(JSON.stringify(template.emptyAnswer)) as TemplateAnswer;
}

function asStringList(value: unknown): string[] {
  return Array.isArray(value) ? (value as string[]) : [];
}

function asStageList(value: unknown): TimelineStage[] {
  return Array.isArray(value) ? (value as TimelineStage[]) : [];
}

function buildPrompt(template: ProposalTemplate, answers: TemplateAnswer, pending: string[]): { system: string; user: string } {
  const system = [
    "你是星图的策划书助手，负责把用户填写的结构化答案整理成一份完整的 Markdown 策划书。",
    `模板：${template.name}（${template.description}）`,
    "",
    "规则：",
    "1. 只使用用户提供的信息，严禁编造数据、文献结论或调研现状；缺失的信息写「（待补充）」。",
    "2. 按模板字段顺序组织：标题、一句话、问题、现状、假设、机制、验证、风险、资源、时间线、参考。",
    "3. 不要写「综上所述」「值得研究」这类替用户下结论的话；结论留空。",
    "4. 用二级标题分节，语言简洁，面向中文读者。",
    "5. 参考字段只列用户提供的条目，不自行检索或补充文献。",
  ].join("\n");
  const user = [
    "以下是我填写的结构化答案（JSON）：",
    "```json",
    JSON.stringify(answers, null, 2),
    "```",
    pending.length > 0 ? `\n以下字段用户明确跳过或答不出，请标「（待补充）」：${pending.join("、")}` : "",
    "\n请据此生成完整策划书 Markdown。",
  ].join("\n");
  return { system, user };
}

export default function PlanPage() {
  const providers = useProviders((s) => s.providers);
  const selectedProviderId = useProviders((s) => s.selectedProviderId);
  const selectedModel = useProviders((s) => s.selectedModel);

  const [template, setTemplate] = useState<ProposalTemplate>(TEMPLATES[0]);
  const [answers, setAnswers] = useState<TemplateAnswer>(() => emptyAnswerFrom(TEMPLATES[0]));
  const [pending, setPending] = useState<string[]>([]);
  const [step, setStep] = useState(0);
  const [generating, setGenerating] = useState(false);
  const [generatedMd, setGeneratedMd] = useState("");
  const [projects, setProjects] = useState<ProjectRow[]>([]);
  const [projectId, setProjectId] = useState("");
  const [documents, setDocuments] = useState<DocumentRow[]>([]);
  const [selectedDoc, setSelectedDoc] = useState<DocumentRow | null>(null);
  const [note, setNote] = useState("");
  const [error, setError] = useState<IpcError | null>(null);
  const [busy, setBusy] = useState(false);

  const fieldByKey = useMemo(() => {
    const map = new Map<string, TemplateField>();
    for (const field of template.fields) map.set(field.key, field);
    return map;
  }, [template]);

  const refreshArchive = async () => {
    const [projectRows, docs] = await Promise.all([api.listProjects(), api.listDocuments(null)]);
    setProjects(projectRows);
    setDocuments(docs);
    if (!projectId && projectRows.length > 0) setProjectId(projectRows[0].id);
  };

  useEffect(() => {
    void (async () => {
      try {
        await api.ensureDefaultProject();
        await refreshArchive();
      } catch (err) {
        setError(toIpcError(err));
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const selectTemplate = (value: ProposalTemplate) => {
    setTemplate(value);
    setAnswers(emptyAnswerFrom(value));
    setPending([]);
    setStep(0);
    setGeneratedMd("");
    setNote("");
  };

  const setAnswer = (key: string, value: unknown) => {
    setAnswers((prev) => ({ ...prev, [key]: value }) as TemplateAnswer);
    setPending((prev) => prev.filter((item) => item !== key));
  };

  const markPending = (key: string) => {
    const field = fieldByKey.get(key);
    if (!field) return;
    if (field.downgrade === "default") {
      setAnswer(key, field.default);
      return;
    }
    setPending((prev) => (prev.includes(key) ? prev : [...prev, key]));
  };

  const provider = providers.find((item) => item.id === selectedProviderId);
  const canGenerate = Boolean(provider) && Boolean(selectedModel.trim()) && !generating;

  const generate = async () => {
    if (!provider) {
      setError(new IpcError({ code: "UNKNOWN", reason: "config_error", message: "请先在设置页配置厂商与 key" }));
      return;
    }
    if (provider.requiresKey && !provider.keyConfigured) {
      setError(
        new IpcError({
          code: "UNKNOWN",
          reason: "no_api_key",
          message: `${provider.name} 还没有配置 API key`,
          hint: "到设置页填入 key 并保存",
        }),
      );
      return;
    }
    const { system, user } = buildPrompt(template, answers, pending);
    const requestId = `plan-${Date.now()}`;
    setGenerating(true);
    setError(null);
    setGeneratedMd("");
    setNote("");
    try {
      await api.chatStream(
        {
          providerId: provider.id,
          model: selectedModel.trim(),
          messages: [{ role: "user", content: user }],
          system,
          temperature: 0.3,
          maxTokens: 4000,
        },
        requestId,
        null,
        (event: ChatEvent) => {
          if (event.type === "delta") {
            setGeneratedMd((prev) => prev + event.content);
          } else if (event.type === "error") {
            setError(toIpcError(event.error));
          }
        },
      );
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setGenerating(false);
    }
  };

  const saveDocument = async () => {
    if (!generatedMd.trim()) {
      setNote("先点「生成策划书」再保存。");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      let targetProject = projectId;
      if (!targetProject) {
        targetProject = await api.ensureDefaultProject();
        setProjectId(targetProject);
      }
      const title =
        (typeof answers.title === "string" && answers.title.trim()) ||
        `${template.name}-${new Date().toLocaleDateString("zh-CN")}`;
      await api.saveDocument(targetProject, template.id, title, JSON.stringify(answers), generatedMd);
      setNote("已存入档案库 documents 表");
      await refreshArchive();
    } catch (err) {
      setError(toIpcError(err));
    } finally {
      setBusy(false);
    }
  };

  const currentStep = STEPS[step];
  const isPreview = step >= STEPS.length;

  return (
    <section className="page plan-page">
      <header className="page-head plan-head">
        <h1>策划书</h1>
        <div className="muted small">三套模板 · 分步提问 · LLM 生成 · 存 documents · 导出 md</div>
        <label className="field plan-project">
          <span>归属项目</span>
          <select value={projectId} onChange={(e) => setProjectId(e.target.value)}>
            {projects.map((project) => (
              <option key={project.id} value={project.id}>
                {project.name}
              </option>
            ))}
          </select>
        </label>
      </header>

      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      <div className="template-row">
        {TEMPLATES.map((item) => (
          <button
            key={item.id}
            type="button"
            className={`template-card${item.id === template.id ? " active" : ""}`}
            onClick={() => selectTemplate(item)}
          >
            <strong>{item.name}</strong>
            <span className="muted small">{item.description}</span>
          </button>
        ))}
      </div>

      <div className="wizard">
        <div className="wizard-steps">
          {STEPS.map((item, index) => (
            <div key={item.title} className={`wizard-step${index === step ? " active" : ""}${index < step ? " done" : ""}`}>
              <span className="wizard-index">{index + 1}</span>
              {item.title}
            </div>
          ))}
          <div className={`wizard-step${isPreview ? " active" : ""}`}>
            <span className="wizard-index">✓</span>
            预览与生成
          </div>
        </div>

        {!isPreview && (
          <div className="card wizard-body">
            <div className="card-head">
              <h3>
                第 {step + 1} 步 · {currentStep.title}
              </h3>
              <span className="muted small">答不出可以跳过，生成时会标「待补充」，不硬卡</span>
            </div>
            {currentStep.keys.map((key) => {
              const field = fieldByKey.get(key);
              if (!field) return null;
              const raw = answers[key];
              const isPending = pending.includes(key);
              return (
                <div key={key} className={`field-block${isPending ? " pending" : ""}`}>
                  <div className="field-label">
                    <span>
                      {field.label}
                      {field.required && <em className="req"> *</em>}
                    </span>
                    <span className="muted small">
                      降级：{field.downgrade === "ask" ? "追问一次" : field.downgrade === "default" ? "自动默认值" : "留空待补"}
                    </span>
                  </div>
                  <div className="muted small help">{field.help}</div>
                  {field.type === "text" && (
                    <input value={String(raw ?? "")} placeholder={field.placeholder} onChange={(e) => setAnswer(key, e.target.value)} />
                  )}
                  {field.type === "textarea" && (
                    <textarea
                      rows={4}
                      value={String(raw ?? "")}
                      placeholder={field.placeholder}
                      onChange={(e) => setAnswer(key, e.target.value)}
                    />
                  )}
                  {field.type === "string-list" && (
                    <textarea
                      rows={4}
                      value={asStringList(raw).join("\n")}
                      placeholder={`${field.placeholder}\n（每行一条）`}
                      onChange={(e) => setAnswer(key, e.target.value.split("\n").filter((line) => line.trim().length > 0))}
                    />
                  )}
                  {field.type === "stage-list" && (
                    <div className="stage-list">
                      {asStageList(raw).map((stage, index) => (
                        <div key={index} className="stage-row">
                          <input
                            placeholder="阶段（如 预实验）"
                            value={stage.stage}
                            onChange={(e) => {
                              const next = asStageList(answers[key]).slice();
                              next[index] = { ...next[index], stage: e.target.value };
                              setAnswer(key, next);
                            }}
                          />
                          <input
                            placeholder="周期（如 3 个月）"
                            value={stage.duration}
                            onChange={(e) => {
                              const next = asStageList(answers[key]).slice();
                              next[index] = { ...next[index], duration: e.target.value };
                              setAnswer(key, next);
                            }}
                          />
                          <input
                            placeholder="里程碑"
                            value={stage.milestone}
                            onChange={(e) => {
                              const next = asStageList(answers[key]).slice();
                              next[index] = { ...next[index], milestone: e.target.value };
                              setAnswer(key, next);
                            }}
                          />
                          <button
                            type="button"
                            className="btn ghost"
                            onClick={() => setAnswer(key, asStageList(answers[key]).filter((_, i) => i !== index))}
                          >
                            ×
                          </button>
                        </div>
                      ))}
                      <button
                        type="button"
                        className="btn ghost"
                        onClick={() => setAnswer(key, [...asStageList(answers[key]), { stage: "", duration: "", milestone: "" }])}
                      >
                        ＋ 加一个阶段
                      </button>
                    </div>
                  )}
                  <div className="field-actions">
                    {isPending && <span className="pending-tag">已标记待补充</span>}
                    <span className="muted small">可跳过：{field.skipWhen}</span>
                    <button type="button" className="link" onClick={() => markPending(key)}>
                      跳过 / 待补
                    </button>
                  </div>
                </div>
              );
            })}
            <div className="wizard-nav">
              <button type="button" className="btn ghost" disabled={step === 0} onClick={() => setStep((value) => value - 1)}>
                上一步
              </button>
              <button type="button" className="btn primary" onClick={() => setStep((value) => value + 1)}>
                {step === STEPS.length - 1 ? "完成，去预览" : "下一步"}
              </button>
            </div>
          </div>
        )}

        {isPreview && (
          <div className="card wizard-body">
            <div className="card-head">
              <h3>预览与生成</h3>
              <button type="button" className="btn ghost" onClick={() => setStep(STEPS.length - 1)}>
                返回修改
              </button>
            </div>
            <div className="preview-grid">
              {template.fields.map((field) => {
                const raw = answers[field.key];
                const isPending = pending.includes(field.key);
                const display =
                  field.type === "string-list"
                    ? asStringList(raw).join("；")
                    : field.type === "stage-list"
                      ? asStageList(raw).map((stage) => `${stage.stage}/${stage.duration}/${stage.milestone}`).join("；")
                      : String(raw ?? "");
                return (
                  <div key={field.key} className={`preview-row${isPending ? " pending" : ""}`}>
                    <span className="muted small">{field.label}</span>
                    <span>{display || <span className="muted">（{isPending ? "待补充" : "空"}）</span>}</span>
                  </div>
                );
              })}
            </div>
            <div className="row generate-row">
              <button type="button" className="btn primary" onClick={() => void generate()} disabled={!canGenerate}>
                {generating ? "生成中…" : "生成策划书"}
              </button>
              <button type="button" className="btn" onClick={() => void saveDocument()} disabled={busy || !generatedMd.trim()}>
                存入档案库
              </button>
              <span className="muted small">
                模型：{provider?.name ?? "未选择"} / {selectedModel || "未选择"}
              </span>
            </div>
            {note && <div className="inline-note ok">{note}</div>}
            {generatedMd && (
              <div className="card document-preview">
                <Markdown content={generatedMd} />
              </div>
            )}
          </div>
        )}
      </div>

      <div className="card">
        <div className="card-head">
          <h3>已保存的策划文档（{documents.length}）</h3>
        </div>
        {documents.length === 0 && <div className="muted small">还没有文档。</div>}
        {documents.map((document) => (
          <div key={document.id} className="doc-row">
            <div>
              <strong>{document.title}</strong>
              <div className="muted small">
                {document.templateId} · v{document.version} · {new Date(document.updatedAt).toLocaleString("zh-CN")}
              </div>
            </div>
            <div className="row">
              <button type="button" className="btn ghost" onClick={() => setSelectedDoc(document)}>
                预览
              </button>
              <button
                type="button"
                className="btn"
                onClick={() =>
                  void (async () => {
                    try {
                      const path = await api.exportDocumentMd(document.id);
                      window.alert(`已导出 Markdown：\n${path}`);
                    } catch (err) {
                      setError(toIpcError(err));
                    }
                  })()
                }
              >
                导出 md
              </button>
              <button
                type="button"
                className="btn danger"
                onClick={() => {
                  if (window.confirm(`删除文档「${document.title}」？`)) {
                    void (async () => {
                      try {
                        await api.deleteDocument(document.id);
                        if (selectedDoc?.id === document.id) setSelectedDoc(null);
                        await refreshArchive();
                      } catch (err) {
                        setError(toIpcError(err));
                      }
                    })();
                  }
                }}
              >
                删除
              </button>
            </div>
          </div>
        ))}
        {selectedDoc && (
          <div className="card document-preview">
            <div className="card-head">
              <h3>{selectedDoc.title}</h3>
              <button type="button" className="link" onClick={() => setSelectedDoc(null)}>
                关闭
              </button>
            </div>
            <Markdown content={selectedDoc.renderedMd} />
          </div>
        )}
      </div>
    </section>
  );
}
