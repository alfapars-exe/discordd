/** PrivacyPage — Public privacy policy page. */

import LegalPageLayout, { type LegalSection } from "./LegalPageLayout";

const SECTIONS: LegalSection[] = [
  ["introTitle", "introDesc"],
  ["dataCollectedTitle", null, "dataItem1", "dataItem2", "dataItem3", "dataItem4"],
  ["dataUsageTitle", "dataUsageDesc", "usageItem1", "usageItem2", "usageItem3"],
  ["noTrackingTitle", "noTrackingDesc"],
  ["dataSharingTitle", "dataSharingDesc"],
  ["selfHostTitle", "selfHostDesc"],
  ["deletionTitle", "deletionDesc"],
  ["contactTitle", "contactDesc"],
];

function PrivacyPage() {
  return <LegalPageLayout ns="privacy" sections={SECTIONS} />;
}

export default PrivacyPage;
