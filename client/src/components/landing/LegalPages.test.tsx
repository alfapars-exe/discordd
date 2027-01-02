/**
 * Public legal pages — the text must sit inside .lp-content. The landing
 * background is a fixed, nearly opaque layer; anything outside that
 * positioned wrapper is painted underneath it and becomes unreadable.
 */

import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { changeLanguage } from "../../i18n";
import PrivacyPage from "./PrivacyPage";
import TermsPage from "./TermsPage";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key, i18n: { language: "tr" } }),
}));
vi.mock("../../i18n", () => ({ changeLanguage: vi.fn() }));
vi.mock("../../styles/landing.css", () => ({}));

beforeEach(() => {
  vi.clearAllMocks();
});

describe.each([
  ["TermsPage", TermsPage],
  ["PrivacyPage", PrivacyPage],
])("%s", (_name, Page) => {
  it("keeps the text and the footer above the background layer", () => {
    render(<MemoryRouter><Page /></MemoryRouter>);
    expect(screen.getByRole("main").closest(".lp-content")).not.toBeNull();
    expect(screen.getByRole("contentinfo").closest(".lp-content")).not.toBeNull();
  });

  it("offers the landing page's language switch", () => {
    render(<MemoryRouter><Page /></MemoryRouter>);
    expect(screen.getByRole("button", { name: "TR" })).toHaveClass("lp-nav-lang-btn--active");
    const en = screen.getByRole("button", { name: "EN" });
    expect(en).not.toHaveClass("lp-nav-lang-btn--active");
    fireEvent.click(en);
    expect(changeLanguage).toHaveBeenCalledWith("en");
  });
});
