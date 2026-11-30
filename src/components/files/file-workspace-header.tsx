"use client"

import { useMemo } from "react"
import {
  Code,
  Copy,
  Download,
  EllipsisVertical,
  ExternalLink,
  Eye,
  ShieldCheck,
  ShieldOff,
} from "lucide-react"
import { useTranslations } from "next-intl"
import { toast } from "sonner"
import {
  isDesktop,
  isLocalDesktop,
  openLocalFile,
  openUrl,
} from "@/lib/platform"
import { withSandboxCsp } from "@/lib/html-preview-inline"
import { isHtmlPreviewable } from "@/lib/language-detect"
import {
  downloadWorkspaceFile,
  isWorkspaceFileApiAvailable,
  WORKSPACE_DOWNLOAD_CANCELLED,
} from "@/lib/api"
import { toErrorMessage } from "@/lib/app-error"
import { findOwningFolder, splitAbsPath } from "@/lib/file-open-target"
import { useAppWorkspaceStore } from "@/stores/app-workspace-store"
import {
  useWorkspaceActions,
  useWorkspaceFileTabs,
} from "@/contexts/workspace-context"
import { FilePathBreadcrumb } from "@/components/files/file-path-breadcrumb"
import { useHtmlPreviewControls } from "@/components/files/html-preview-controls"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { cn, copyTextFromMenu } from "@/lib/utils"

/**
 * Desktop file-detail header: the active file's name on the left, its file-type
 * actions on the right — the markdown/html preview⇄source toggle, the HTML
 * preview's own controls (see below), a download button where the file lives on
 * a machine this window cannot reach into, and a "more" menu for everything
 * that does not earn a permanent button (open in the system browser, copy path).
 * Maximize/restore lives in the file tab strip
 * (`FileWorkspaceTabBar`, embedded) instead, flush right of the tabs.
 *
 * An HTML preview rendered in this column draws NO header strip of its own
 * (`chrome="hoisted"`); it publishes its controls and they are shown here, so
 * the document sits under one row of chrome instead of two. Its scripts switch
 * stays a visible button — it is the one security decision on this row, and a
 * toggle whose state you cannot see without opening a menu is not a toggle.
 * The other surfaces that render the same preview (the transcript's file
 * viewer drawer, the canvas file card) have no such header and keep the
 * preview's own strip.
 *
 * Rendered in two places (`app/workspace/layout.tsx`): under the desktop file
 * column's tab strip, and as the mobile file view's header.
 *
 * Sits above every `FileWorkspacePanel` render branch (editor / preview /
 * diff / image / PDF / office), so it wraps them all uniformly.
 */
export function FileWorkspaceHeader() {
  const t = useTranslations("Folder.fileWorkspace")
  // Copying a path is the file tree's own menu row, word for word — same
  // action, same wording, no second set of strings to keep in step.
  const tFileTree = useTranslations("Folder.fileTreeTab")
  const { activeFileTab, activeFileTabId, previewFileTabIds } =
    useWorkspaceFileTabs()
  const { toggleFileTabPreview } = useWorkspaceActions()
  // Present only while an HTML preview is on screen in this column — its
  // renderer publishes them and takes them away when it unmounts.
  const preview = useHtmlPreviewControls(activeFileTabId)
  // Where the download button's ticket is rooted (see below). Inside a
  // registered folder: that folder, with the path relative to it — the request
  // the file tree's own download row makes. In no registered folder: the
  // file's own directory and its name, which is the root the editor reads it
  // through (`readFileForEdit(dir, name)`), so every file this column can show
  // can also be downloaded. Resolved before the early return below — hooks are
  // unconditional.
  const allFolders = useAppWorkspaceStore((s) => s.allFolders)
  const activeAbsPath = activeFileTab?.path ?? null
  const downloadTarget = useMemo(() => {
    if (!activeAbsPath) return null
    const owning = findOwningFolder(activeAbsPath, allFolders)
    if (owning) return { rootPath: owning.rootPath, path: owning.relPath }
    const io = splitAbsPath(activeAbsPath)
    return io ? { rootPath: io.rootPath, path: io.ioPath } : null
  }, [activeAbsPath, allFolders])

  if (!activeFileTab) return null

  const displayTitle = activeFileTab.title

  const isDiff =
    activeFileTab.kind === "diff" || activeFileTab.kind === "rich-diff"
  const isDirty =
    activeFileTab.kind === "file" && Boolean(activeFileTab.isDirty)
  // Mirror the gating the file tab strip used (file-workspace-tab-bar.tsx):
  // preview toggle for markdown/html, browser-open for html.
  const canPreview =
    activeFileTab.kind === "file" &&
    (activeFileTab.language === "markdown" ||
      isHtmlPreviewable(activeFileTab.path))
  const canOpenInBrowser =
    activeFileTab.kind === "file" &&
    !activeFileTab.loading &&
    isHtmlPreviewable(activeFileTab.path) &&
    (!isDesktop() || isLocalDesktop())
  const isPreviewActive =
    canPreview && activeFileTabId
      ? previewFileTabIds.has(activeFileTabId)
      : false
  const path = activeFileTab.path
  // The menu is worth a button only if it has something in it: a diff tab has
  // no path to copy and nothing to open.
  const hasMenu = Boolean(path)
  // Downloading is for the windows whose workspace lives on ANOTHER machine —
  // the server-hosted build, or a remote-desktop window: there the bytes have
  // to be brought to the user, and a download ticket is how they travel (the
  // same route the file tree's own download row takes, and the same gate:
  // `isWorkspaceFileApiAvailable`). A local desktop window already has the
  // file on disk, where the button would be dead weight. Only a file tab: a
  // diff shows two versions of a file, and even the one that carries the
  // file's absolute path (the external-conflict compare) is not the file.
  const canDownload =
    activeFileTab.kind === "file" &&
    downloadTarget !== null &&
    isWorkspaceFileApiAvailable()

  const handleDownload = () => {
    if (!downloadTarget) return
    const name = activeFileTab.title
    void (async () => {
      try {
        const result = await downloadWorkspaceFile(
          downloadTarget.rootPath,
          downloadTarget.path,
          name
        )
        // Web hands the transfer to the browser's own download manager
        // ("started"), which reports its progress itself — a toast there would
        // be noise. Only the remote-desktop save dialog has an outcome worth
        // reporting.
        if (result.status === "started") return
        if (result.status === WORKSPACE_DOWNLOAD_CANCELLED) return
        if (result.savedPath) {
          toast.success(tFileTree("toasts.downloadSaved", { name }), {
            description: result.savedPath,
          })
        }
      } catch (error) {
        toast.error(tFileTree("toasts.downloadFailed", { name }), {
          description: toErrorMessage(error),
        })
      }
    })()
  }

  const actionBtn =
    "flex h-7 w-7 shrink-0 items-center justify-center rounded-full hover:bg-primary/8 transition-colors"

  return (
    // Transparent like the conversation detail header
    // (conversation-detail-header.tsx): the title header merges with the canvas
    // below it (editor / preview) instead of being a frosted band. With a
    // workspace background image on, the tab strip above it is transparent too,
    // so the whole top of the column reveals the canvas.
    <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border/50 px-3">
      {/* No leading file-type icon — the folder name leads the breadcrumb, and
          the text matches the conversation detail header's `text-sm` title.
          `grow shrink basis-32` rather than `flex-1`: a zero basis makes this
          the first thing flex takes width from, so in a narrow column the file
          name vanished while a passive note next to it kept its full width.
          With a basis it gives way in proportion, like everything else on the
          row. (Longhands on purpose — `flex-1` is a shorthand and would fight
          `basis-*` on generated-CSS order rather than on class order.) */}
      <div className="flex min-w-0 shrink grow basis-32 items-center gap-1.5 text-sm">
        {/* Diff tabs have no single navigable path — keep them as a plain
            title. Plain files render a clickable path breadcrumb. */}
        {isDiff || !activeFileTab.path ? (
          <span
            className="truncate text-foreground/90"
            title={activeFileTab.description ?? displayTitle}
          >
            {displayTitle}
            {isDirty ? " *" : ""}
          </span>
        ) : (
          <FilePathBreadcrumb
            path={activeFileTab.path}
            fileName={activeFileTab.title}
            isDirty={isDirty}
          />
        )}
      </div>
      {/* What gives way in a narrow column, in order: the breadcrumb (it is
          `flex-1` on a zero basis, so it holds no width of its own), then the
          note, then the scripts label down to its bare icon. The icon buttons
          are `shrink-0` and stay whole — a row that squeezes its last button
          out of the container has lost an action, not saved space. */}
      <div className="flex min-w-0 shrink items-center gap-0.5">
        {preview && (
          <button
            type="button"
            onClick={preview.scripts.toggle}
            aria-pressed={preview.scripts.on}
            title={preview.scripts.hint}
            className={cn(
              "inline-flex h-7 min-w-0 items-center gap-1.5 rounded-full px-2.5 text-xs transition-colors disabled:opacity-50",
              preview.scripts.on
                ? "text-amber-600 hover:bg-amber-500/10 dark:text-amber-500"
                : "text-muted-foreground hover:bg-primary/8"
            )}
          >
            {preview.scripts.on ? (
              <ShieldOff className="h-3.5 w-3.5 shrink-0" />
            ) : (
              <ShieldCheck className="h-3.5 w-3.5 shrink-0" />
            )}
            <span className="truncate">{preview.scripts.label}</span>
          </button>
        )}
        {canPreview && activeFileTabId && (
          <button
            type="button"
            onClick={() => toggleFileTabPreview(activeFileTabId)}
            className={cn(actionBtn, isPreviewActive && "text-primary")}
            aria-label={isPreviewActive ? t("editSource") : t("preview")}
            title={isPreviewActive ? t("editSource") : t("preview")}
          >
            {isPreviewActive ? (
              <Code className="h-4 w-4" />
            ) : (
              <Eye className="h-4 w-4" />
            )}
          </button>
        )}
        {canDownload && (
          <button
            type="button"
            onClick={handleDownload}
            className={actionBtn}
            aria-label={tFileTree("download")}
            title={tFileTree("download")}
          >
            <Download className="h-4 w-4" />
          </button>
        )}
        {hasMenu && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <button
                type="button"
                className={actionBtn}
                aria-label={t("more")}
                title={t("more")}
              >
                <EllipsisVertical className="h-4 w-4" />
              </button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-auto min-w-48">
              {canOpenInBrowser && path && (
                <DropdownMenuItem
                  onSelect={() => {
                    if (isLocalDesktop()) {
                      void openLocalFile(path).catch((error) =>
                        toast.error(toErrorMessage(error))
                      )
                      return
                    }

                    // Keep the file isolated from the app's origin in a new tab.
                    const frame = document.createElement("iframe")
                    frame.setAttribute("sandbox", "")
                    frame.title = activeFileTab.title
                    frame.srcdoc = withSandboxCsp(
                      preview?.inlined ?? activeFileTab.content
                    )
                    frame.style.cssText =
                      "position:fixed;inset:0;width:100%;height:100%;border:0"
                    const url = URL.createObjectURL(
                      new Blob([frame.outerHTML], { type: "text/html" })
                    )
                    void openUrl(url)
                    window.setTimeout(() => URL.revokeObjectURL(url), 60_000)
                  }}
                >
                  <ExternalLink />
                  {t("openInSystemBrowser")}
                </DropdownMenuItem>
              )}
              {path && (
                <>
                  {/* Deferred: a menu item that copies while the menu is still
                      open loses the selection to Radix's focus scope in the
                      web build's execCommand fallback. */}
                  <DropdownMenuItem
                    onSelect={() => {
                      void copyTextFromMenu(path).then((ok) => {
                        toast[ok ? "success" : "error"](
                          tFileTree(
                            ok ? "toasts.pathCopied" : "toasts.copyPathFailed"
                          )
                        )
                      })
                    }}
                  >
                    <Copy />
                    {tFileTree("copyPath")}
                  </DropdownMenuItem>
                </>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </div>
    </div>
  )
}
