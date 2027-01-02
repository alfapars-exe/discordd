/** LegalPageLayout — Public terms and privacy pages: shared header, text and footer. Reuses landing page styling. */

import { useTranslation } from "react-i18next";
import { Link } from "react-router-dom";
import { changeLanguage, type Language } from "../../i18n";
import "../../styles/landing.css";

/** Translation keys of one section: heading, paragraph (if any), then list items. */
export type LegalSection = [title: string, text: string | null, ...items: string[]];

type LegalPageLayoutProps = {
  /** Translation namespace that holds the page's text. */
  ns: "terms" | "privacy";
  sections: LegalSection[];
};

function LegalPageLayout({ ns, sections }: LegalPageLayoutProps) {
  const { t, i18n } = useTranslation(ns);

  const currentLang: Language = i18n.language?.startsWith("tr") ? "tr" : "en";

  return (
    <div className="landing-page">
      <div className="lp-content">
        {/* Nav */}
        <nav className="lp-nav">
          <Link className="lp-nav-left" to="/" style={{ color: "inherit", textDecoration: "none" }}>
            <img src="/hlogo.png" alt="HiChat!" className="lp-nav-logo-img" />
            <span className="lp-nav-brand">{t("appName", { ns: "common" })}</span>
          </Link>
          <div className="lp-nav-lang">
            {(["en", "tr"] as const).map((l) => (
              <button
                key={l}
                className={`lp-nav-lang-btn${currentLang === l ? " lp-nav-lang-btn--active" : ""}`}
                onClick={() => void changeLanguage(l)}
              >
                {l.toUpperCase()}
              </button>
            ))}
          </div>
        </nav>

        {/* Content */}
        <main className="privacy-content">
          <h1>{t("title")}</h1>
          <p className="privacy-updated">{t("lastUpdated")}</p>

          {sections.map(([title, text, ...items]) => (
            <section key={title}>
              <h2>{t(title)}</h2>
              {text && <p>{t(text)}</p>}
              {items.length > 0 && (
                <ul>
                  {items.map((item) => <li key={item}>{t(item)}</li>)}
                </ul>
              )}
            </section>
          ))}
        </main>

        {/* Footer */}
        <footer className="lp-footer">
          <div className="lp-footer-left">
            <img src="/hlogo.png" alt="HiChat!" className="lp-footer-logo-img" />
            <span className="lp-footer-copy">{t("footerCopy")}</span>
          </div>
        </footer>
      </div>
    </div>
  );
}

export default LegalPageLayout;
