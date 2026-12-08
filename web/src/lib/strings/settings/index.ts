import { notifications } from "./notifications";
import { importSection, revisions } from "./revisions";
import { backups, certificate, fileImport, schedules, site, support, tabs, users } from "./site";

export const settings = {
  tabs,
  users,
  support,
  backups,
  site,
  certificate,
  schedules,
  importLink: "Import from the devices",
  fileImportLink: "Import a file",
  fileImport,
  import: importSection,
  revisions,
  notifications,
} as const;
