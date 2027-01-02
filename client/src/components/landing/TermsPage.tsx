/** TermsPage — Public terms of service page. */

import LegalPageLayout, { type LegalSection } from "./LegalPageLayout";

const SECTIONS: LegalSection[] = [
  ["acceptanceTitle", "acceptanceDesc"],
  ["serviceTitle", "serviceDesc"],
  ["accountTitle", "accountDesc"],
  ["contentTitle", "contentDesc"],
  ["conductTitle", "conductDesc", "conductItem1", "conductItem2", "conductItem3", "conductItem4", "conductItem5"],
  ["ipTitle", "ipDesc"],
  ["disclaimerTitle", "disclaimerDesc"],
  ["liabilityTitle", "liabilityDesc"],
  ["indemnityTitle", "indemnityDesc"],
  ["terminationTitle", "terminationDesc"],
  ["copyrightTitle", "copyrightDesc"],
  ["selfHostTitle", "selfHostDesc"],
  ["voiceTitle", "voiceDesc"],
  ["changesTitle", "changesDesc"],
  ["lawTitle", "lawDesc"],
  ["contactTitle", "contactDesc"],
];

function TermsPage() {
  return <LegalPageLayout ns="terms" sections={SECTIONS} />;
}

export default TermsPage;
