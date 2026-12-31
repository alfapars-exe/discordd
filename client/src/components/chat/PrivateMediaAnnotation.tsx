import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import type { UserMediaLabel } from "../../api/mediaLabels";
import { mediaLabels, usePrivateMediaLabel, type MediaAnnotationSource } from "../../hooks/usePrivateMediaLabel";

export type { MediaAnnotationSource };

/** The parent keys this component by owner, source, revision and media identity. */
export default function PrivateMediaAnnotation({ source, identity, owner, onVisibilityReset, children }: {
  source: MediaAnnotationSource; identity: string; owner: string;
  onVisibilityReset?: () => void;
  children: (label: UserMediaLabel | undefined, canAnalyze: boolean) => ReactNode;
}) {
  const { t } = useTranslation("chat");
  const { status, label, canAnalyze, loaded, selection, unchanged, select, save, reload } = usePrivateMediaLabel({ source, identity, owner, onVisibilityReset });

  return <div className="private-media-annotation">
    {children(label, canAnalyze)}
    <details>
      <summary>{t("mediaAnnotationTitle")}</summary>
      <p>{t("mediaAnnotationPrivate")}</p>
      {status === "loading" && <p role="status">{t("mediaAnnotationLoading")}</p>}
      {status === "error" || status === "conflict" ? <div role="alert"><p>{t(status === "conflict" ? "mediaAnnotationConflict" : "mediaAnnotationError")}</p><button type="button" onClick={reload}>{t("mediaAnnotationRetry")}</button></div> : loaded && <>
        <label>{t("mediaAnnotationTitle")} <select value={selection} disabled={status !== "ready"} onChange={(event) => select(event.target.value as UserMediaLabel | "")}>
          <option value="">{t("mediaAnnotationUnset")}</option>
          {mediaLabels.map((value) => <option key={value} value={value}>{t(`mediaAnnotation_${value}`)}</option>)}
        </select></label>
        <button type="button" disabled={status !== "ready" || unchanged} onClick={() => void save()}>{t("mediaAnnotationSave")}</button>
        {status === "saving" && <p role="status">{t("mediaAnnotationSaving")}</p>}
      </>}
    </details>
  </div>;
}
