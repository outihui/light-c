// ============================================================================
// 聊天记录迁移模块（微信 / QQ）
//
// 把聊天数据整体搬到其他磁盘，并在原位置保留指向新目录的目录联接：
// QQ / 微信仍按原路径读写，聊天记录照常查看。前端只维护选择与展示状态，
// 迁移校验、复制、校验、切换、迁回与修复都由 Rust 侧完成。
// ============================================================================

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { listen } from '@tauri-apps/api/event';
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  FolderInput,
  FolderOpen,
  Loader2,
  RefreshCw,
  Wrench,
} from 'lucide-react';
import { ModuleCard } from '../ModuleCard';
import { ModuleScanProgress } from '../ModuleScanProgress';
import { ModuleDeleteProgress } from '../ModuleDeleteProgress';
import { ConfirmDialog } from '../ConfirmDialog';
import { EmptyState } from '../EmptyState';
import { useToast } from '../Toast';
import { useModuleDashboard } from '../../contexts/DashboardContext';
import { openInFolder, pickFolderDialog } from '../../api/commands';
import {
  cancelChatMigration,
  listChatMigrations,
  migrateChatData,
  repairChatMapping,
  restoreChatMigration,
  scanChatDataRoots,
} from '../../api/chatMigration';
import type {
  ChatDataRoot,
  ChatMigrationInfo,
  ChatMigrationProgress,
  ChatMigrationStatus,
} from '../../types/chatMigration';
import { formatSize } from '../../utils/format';
import type { ModuleRenderProps } from './moduleProps';

interface PendingMigrate {
  root: ChatDataRoot;
  /** 用户选中的新位置文件夹，新目录 = 该文件夹 + 原目录名 */
  targetParent: string;
}

/** 取路径最后一段（兼容 / 与 \）。 */
function baseName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function joinWindowsPath(parent: string, child: string): string {
  return `${parent.replace(/[\\/]+$/, '')}\\${child}`;
}

function formatTimestamp(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}

function statusBadgeClass(status: ChatMigrationStatus): string {
  if (status === 'active') return 'bg-[var(--brand-green-10)] text-[var(--brand-green)]';
  if (status === 'missing') return 'bg-[var(--color-danger)]/10 text-[var(--color-danger)]';
  return 'bg-[var(--color-warning)]/10 text-[var(--color-warning)]';
}

export function ChatMigrationModule({ isPageActive = true }: ModuleRenderProps) {
  const { t: navT } = useTranslation('nav');
  const { t } = useTranslation('common');
  const { t: moduleT } = useTranslation('modules');
  const { moduleState, updateModuleState, oneClickScanTrigger } = useModuleDashboard('chatMigration');
  const { showToast } = useToast();

  const [roots, setRoots] = useState<ChatDataRoot[] | null>(null);
  const [mappings, setMappings] = useState<ChatMigrationInfo[]>([]);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<ChatMigrationProgress | null>(null);
  const [pendingMigrate, setPendingMigrate] = useState<PendingMigrate | null>(null);
  const [pendingRestore, setPendingRestore] = useState<ChatMigrationInfo | null>(null);
  const [pendingRepair, setPendingRepair] = useState<ChatMigrationInfo | null>(null);

  const scanningRef = useRef(false);
  const autoScannedRef = useRef(false);
  const lastScanTrigger = useRef(0);

  // 进度事件：只在后端执行迁移 / 迁回过程中发出。事件监听只注册一次，页面切走也不丢。
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    listen<ChatMigrationProgress>('chat-migration:progress', (event) => {
      if (!disposed) setProgress(event.payload);
    }).then((dispose) => {
      if (disposed) dispose();
      else unlisten = dispose;
    }).catch((error) => {
      if (!disposed) console.warn('监听聊天记录迁移进度失败:', error);
    });
    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  const scan = useCallback(async () => {
    // 并发触发（首次打开自动扫描 + 一键扫描）时不重复请求，避免旧结果后到覆盖新结果。
    if (scanningRef.current) return;
    scanningRef.current = true;
    updateModuleState('chatMigration', { status: 'scanning', error: null });
    try {
      const [rootList, mappingList] = await Promise.all([
        scanChatDataRoots(),
        listChatMigrations(),
      ]);
      setRoots(rootList);
      setMappings(mappingList);
      updateModuleState('chatMigration', {
        status: 'done',
        fileCount: rootList.length,
        totalSize: rootList.reduce((sum, root) => sum + root.totalSize, 0),
      });
    } catch (error) {
      updateModuleState('chatMigration', { status: 'error', error: String(error) });
    } finally {
      scanningRef.current = false;
    }
  }, [updateModuleState]);

  // 首次打开页面时自动扫描一次；之后由扫描按钮 / 一键扫描触发。
  useEffect(() => {
    if (!isPageActive || autoScannedRef.current) return;
    autoScannedRef.current = true;
    void scan();
  }, [isPageActive, scan]);

  useEffect(() => {
    if (oneClickScanTrigger > 0 && oneClickScanTrigger !== lastScanTrigger.current) {
      lastScanTrigger.current = oneClickScanTrigger;
      void scan();
    }
  }, [oneClickScanTrigger, scan]);

  const openFolder = useCallback((path: string) => {
    void openInFolder(path).catch((error) => {
      showToast({
        type: 'error',
        title: moduleT('chatMigration.openFolderFailed'),
        description: String(error),
      });
    });
  }, [moduleT, showToast]);

  const handlePickTarget = useCallback(async (root: ChatDataRoot) => {
    if (busy) return;
    try {
      const folder = await pickFolderDialog(moduleT('chatMigration.pickTargetTitle'));
      if (!folder) return;
      setPendingMigrate({ root, targetParent: folder });
    } catch (error) {
      showToast({
        type: 'error',
        title: moduleT('chatMigration.pickFailed'),
        description: String(error),
      });
    }
  }, [busy, moduleT, showToast]);

  const executeMigrate = useCallback(async () => {
    const request = pendingMigrate;
    if (!request || busy) return;
    setPendingMigrate(null);
    setBusy(true);
    setCancelling(false);
    setProgress(null);
    try {
      const outcome = await migrateChatData(request.root.path, request.targetParent);
      if (outcome.cleanupWarning) {
        // 迁移本身已成功（原路径已可正常访问），只是旧备份没删净，用警告而不是失败提示。
        showToast({
          type: 'warning',
          title: moduleT('chatMigration.migratePartialTitle'),
          description: outcome.cleanupWarning,
          duration: 9000,
        });
      } else {
        showToast({
          type: 'success',
          title: moduleT('chatMigration.migrateSuccess'),
          description: moduleT('chatMigration.migrateSuccessDesc', {
            size: formatSize(outcome.mapping.sizeBytes),
            target: outcome.mapping.targetPath,
          }),
        });
      }
      await scan();
    } catch (error) {
      showToast({
        type: 'error',
        title: moduleT('chatMigration.migrateFailed'),
        description: String(error),
        duration: 8000,
      });
    } finally {
      setBusy(false);
      setCancelling(false);
      setProgress(null);
    }
  }, [busy, moduleT, pendingMigrate, scan, showToast]);

  const executeRestore = useCallback(async () => {
    const mapping = pendingRestore;
    if (!mapping || busy) return;
    setPendingRestore(null);
    setBusy(true);
    setCancelling(false);
    setProgress(null);
    try {
      const outcome = await restoreChatMigration(mapping.id);
      if (outcome.cleanupWarning) {
        showToast({
          type: 'warning',
          title: moduleT('chatMigration.restorePartialTitle'),
          description: outcome.cleanupWarning,
          duration: 9000,
        });
      } else {
        showToast({
          type: 'success',
          title: moduleT('chatMigration.restoreSuccess'),
          description: moduleT('chatMigration.restoreSuccessDesc', { original: outcome.mapping.originalPath }),
        });
      }
      await scan();
    } catch (error) {
      showToast({
        type: 'error',
        title: moduleT('chatMigration.restoreFailed'),
        description: String(error),
        duration: 8000,
      });
    } finally {
      setBusy(false);
      setCancelling(false);
      setProgress(null);
    }
  }, [busy, moduleT, pendingRestore, scan, showToast]);

  const executeRepair = useCallback(async () => {
    const mapping = pendingRepair;
    if (!mapping || busy) return;
    setPendingRepair(null);
    setBusy(true);
    setCancelling(false);
    try {
      await repairChatMapping(mapping.id);
      showToast({
        type: 'success',
        title: moduleT('chatMigration.repairSuccess'),
        description: moduleT('chatMigration.repairSuccessDesc'),
      });
      await scan();
    } catch (error) {
      showToast({
        type: 'error',
        title: moduleT('chatMigration.repairFailed'),
        description: String(error),
        duration: 8000,
      });
    } finally {
      setBusy(false);
      setProgress(null);
    }
  }, [busy, moduleT, pendingRepair, scan, showToast]);

  const handleCancel = useCallback(async () => {
    if (cancelling) return;
    setCancelling(true);
    try {
      await cancelChatMigration();
    } catch (error) {
      setCancelling(false);
      showToast({
        type: 'error',
        title: moduleT('chatMigration.cancelFailed'),
        description: String(error),
      });
    }
  }, [cancelling, moduleT, showToast]);

  const appLabel = useCallback(
    (app: string) => (app === 'wechat' ? moduleT('chatMigration.appWechat') : moduleT('chatMigration.appQq')),
    [moduleT],
  );

  const activeMappingCount = useMemo(
    () => mappings.filter((mapping) => mapping.status === 'active').length,
    [mappings],
  );
  const totalRootBytes = useMemo(
    () => (roots ?? []).reduce((sum, root) => sum + root.totalSize, 0),
    [roots],
  );

  const progressPhase = progress?.phase ?? 'copying';
  // 只有复制 / 校验阶段有确定的总量进度；切换与清理是瞬时阶段，用不确定动画即可。
  const determinate = progressPhase === 'copying' || progressPhase === 'verifying';
  const canCancel = progressPhase === 'copying' || progressPhase === 'verifying';
  const progressPercent = progress && progress.totalBytes > 0
    ? Math.min(100, Math.round((progress.processedBytes / progress.totalBytes) * 100))
    : undefined;
  const phaseLabel = useMemo(() => {
    switch (progressPhase) {
      case 'verifying':
        return moduleT('chatMigration.phase.verifying');
      case 'switching':
        return moduleT('chatMigration.phase.switching');
      case 'cleaning':
        return moduleT('chatMigration.phase.cleaning');
      default:
        return moduleT('chatMigration.phase.copying');
    }
  }, [moduleT, progressPhase]);

  if (!isPageActive) return null;

  return (
    <>
      <ModuleCard
        id="chatMigration"
        title={navT('chatMigration')}
        description={navT('chatMigrationDesc')}
        icon={<FolderInput className="h-6 w-6 text-[var(--brand-green)]" />}
        status={moduleState.status}
        fileCount={roots?.length ?? 0}
        totalSize={0}
        hideTotalSize
        countLabel={moduleT('chatMigration.roots')}
        doneBadgeText={moduleT('chatMigration.scanned')}
        emptyDoneBadgeText={moduleT('chatMigration.noneFound')}
        onScan={() => void scan()}
        scanDisabled={busy}
        scanButtonText={
          moduleState.status === 'scanning'
            ? t('scanningShort')
            : roots
              ? t('rescan')
              : moduleT('chatMigration.scan')
        }
        error={moduleState.error}
        titleExtra={
          <span className="rounded-full bg-[var(--color-warning)]/10 px-2 py-1 text-[0.71rem] font-medium text-[var(--color-warning)]">
            {moduleT('chatMigration.caution')}
          </span>
        }
      >
        <div className="space-y-4 p-5">
          {/* 安全说明：让用户先知道会做什么、不会做什么 */}
          <div className="glass-block rounded-xl border border-[var(--border-color)] bg-[var(--bg-main)] p-4">
            <p className="flex items-center gap-1.5 text-sm font-medium text-[var(--text-primary)]">
              <AlertTriangle className="h-4 w-4 text-[var(--color-warning)]" />
              {moduleT('chatMigration.introTitle')}
            </p>
            <p className="mt-1.5 text-xs leading-relaxed text-[var(--text-muted)]">
              {moduleT('chatMigration.introDesc')}
            </p>
          </div>

          {busy && (
            <div className="space-y-3">
              <ModuleDeleteProgress
                phaseLabel={phaseLabel}
                progressLabel={
                  progress
                    ? moduleT('chatMigration.progressLabel', {
                        processed: formatSize(progress.processedBytes),
                        total: formatSize(progress.totalBytes),
                        files: progress.processedFiles,
                        totalFiles: progress.totalFiles,
                      })
                    : moduleT('chatMigration.starting')
                }
                percent={determinate ? progressPercent : undefined}
                hint={
                  progress?.currentPath
                    ? moduleT('chatMigration.currentFile', { path: progress.currentPath })
                    : moduleT('chatMigration.doNotClose')
                }
              />
              <div className="flex justify-center">
                <button
                  type="button"
                  disabled={!canCancel || cancelling}
                  onClick={() => void handleCancel()}
                  className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-color)] px-3 py-1.5 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {cancelling ? moduleT('chatMigration.cancelling') : moduleT('chatMigration.cancelOperation')}
                </button>
              </div>
            </div>
          )}

          {!busy && moduleState.status === 'scanning' && !roots && (
            <ModuleScanProgress
              title={t('scanningShort')}
              description={moduleT('chatMigration.scanningDesc')}
              icon={<Loader2 className="h-7 w-7 animate-spin text-[var(--brand-green)]" />}
            />
          )}

          {!busy && roots === null && moduleState.status === 'idle' && (
            <EmptyState
              icon={FolderInput}
              title={moduleT('chatMigration.idleTitle')}
              description={moduleT('chatMigration.idleDesc')}
            />
          )}

          {!busy && roots && (
            <>
              <div className="grid grid-cols-3 gap-3">
                <div className="glass-block rounded-xl bg-[var(--bg-main)] p-3 text-center">
                  <p className="text-xl font-bold text-[var(--text-primary)]">{roots.length}</p>
                  <p className="text-xs text-[var(--text-muted)]">{moduleT('chatMigration.roots')}</p>
                </div>
                <div className="rounded-xl bg-[var(--brand-green-10)] p-3 text-center">
                  <p className="text-xl font-bold text-[var(--brand-green)]">{formatSize(totalRootBytes)}</p>
                  <p className="text-xs text-[var(--text-muted)]">{moduleT('chatMigration.totalSize')}</p>
                </div>
                <div className="rounded-xl bg-blue-500/10 p-3 text-center">
                  <p className="text-xl font-bold text-blue-600 dark:text-blue-400">{activeMappingCount}</p>
                  <p className="text-xs text-[var(--text-muted)]">{moduleT('chatMigration.mappedCount')}</p>
                </div>
              </div>

              {roots.length === 0 ? (
                <EmptyState
                  icon={CheckCircle2}
                  title={moduleT('chatMigration.emptyTitle')}
                  description={moduleT('chatMigration.emptyDesc')}
                  tone="success"
                  compact
                />
              ) : (
                <section className="space-y-2">
                  <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                    {moduleT('chatMigration.rootsTitle')}
                  </h3>
                  {roots.map((root) => (
                    <div
                      key={root.path}
                      className="glass-block rounded-xl border border-[var(--border-color)] bg-[var(--bg-main)] p-4"
                    >
                      <div className="flex items-start gap-3">
                        <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-[var(--brand-green-10)]">
                          <FolderInput className="h-5 w-5 text-[var(--brand-green)]" />
                        </div>
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="rounded-full bg-[var(--brand-green-10)] px-2 py-0.5 text-[0.71rem] font-medium text-[var(--brand-green)]">
                              {appLabel(root.app)}
                            </span>
                            <span className="rounded-full bg-[var(--bg-hover)] px-2 py-0.5 text-[0.71rem] text-[var(--text-muted)]">
                              {moduleT(`chatMigration.structure.${root.structure}`)}
                            </span>
                            {(root.isJunction || root.mapped) && (
                              <span className="rounded-full bg-blue-500/10 px-2 py-0.5 text-[0.71rem] font-medium text-blue-600 dark:text-blue-400">
                                {moduleT('chatMigration.mappedBadge')}
                              </span>
                            )}
                          </div>
                          <p className="mt-1.5 break-all font-mono text-[0.79rem] text-[var(--text-secondary)]">
                            {root.path}
                          </p>
                          <p className="mt-1 text-xs text-[var(--text-faint)]">
                            {moduleT('chatMigration.meta', {
                              size: formatSize(root.totalSize),
                              files: root.fileCount.toLocaleString(),
                            })}
                          </p>
                          {root.junctionTarget && (
                            <p className="mt-1 break-all text-xs text-[var(--text-faint)]">
                              {moduleT('chatMigration.junctionTarget', { target: root.junctionTarget })}
                            </p>
                          )}
                          {!root.isJunction && !root.mapped && (
                            <p className="mt-1 text-xs text-[var(--text-faint)]">
                              {moduleT('chatMigration.rootHint')}
                            </p>
                          )}
                        </div>
                        <div className="flex shrink-0 flex-wrap justify-end gap-1.5">
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => openFolder(root.path)}
                            className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-color)] px-2 py-1 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] disabled:opacity-50"
                          >
                            <FolderOpen className="h-3.5 w-3.5" />
                            {moduleT('chatMigration.openOriginal')}
                          </button>
                          {!root.isJunction && !root.mapped && (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => void handlePickTarget(root)}
                              className="inline-flex items-center gap-1 rounded-lg bg-[var(--brand-green)] px-2 py-1 text-xs text-white hover:opacity-90 disabled:opacity-50"
                            >
                              <ArrowRight className="h-3.5 w-3.5" />
                              {moduleT('chatMigration.migrate')}
                            </button>
                          )}
                        </div>
                      </div>
                    </div>
                  ))}
                </section>
              )}

              {mappings.length > 0 && (
                <section className="space-y-2">
                  <h3 className="text-xs font-semibold text-[var(--text-secondary)]">
                    {moduleT('chatMigration.mappingsTitle')}
                  </h3>
                  {mappings.map((mapping) => (
                    <div
                      key={mapping.id}
                      className="glass-block rounded-xl border border-[var(--border-color)] bg-[var(--bg-main)] p-4"
                    >
                      <div className="flex items-start gap-3">
                        <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-[var(--brand-green-10)]">
                          <FolderInput className="h-5 w-5 text-[var(--brand-green)]" />
                        </div>
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="rounded-full bg-[var(--brand-green-10)] px-2 py-0.5 text-[0.71rem] font-medium text-[var(--brand-green)]">
                              {appLabel(mapping.app)}
                            </span>
                            <span className={`rounded-full px-2 py-0.5 text-[0.71rem] font-medium ${statusBadgeClass(mapping.status)}`}>
                              {moduleT(`chatMigration.status.${mapping.status}`)}
                            </span>
                            <span className="text-[0.71rem] text-[var(--text-faint)]">
                              {moduleT('chatMigration.migratedAt', { time: formatTimestamp(mapping.createdAt) })}
                            </span>
                          </div>
                          <p className="mt-1.5 break-all font-mono text-[0.79rem] text-[var(--text-secondary)]">
                            {mapping.originalPath}
                          </p>
                          <p className="mt-0.5 break-all font-mono text-[0.79rem] text-[var(--text-muted)]">
                            → {mapping.targetPath}
                          </p>
                          {mapping.status !== 'active' && (
                            <p className="mt-1 text-xs text-[var(--color-warning)]">
                              {moduleT(`chatMigration.statusDetail.${mapping.status}`)}
                            </p>
                          )}
                          <p className="mt-1 text-xs text-[var(--text-faint)]">
                            {moduleT('chatMigration.meta', {
                              size: formatSize(mapping.sizeBytes),
                              files: mapping.fileCount.toLocaleString(),
                            })}
                          </p>
                        </div>
                        <div className="flex shrink-0 flex-wrap justify-end gap-1.5">
                          <button
                            type="button"
                            disabled={busy || mapping.status === 'missing'}
                            onClick={() => openFolder(mapping.targetPath)}
                            className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-color)] px-2 py-1 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] disabled:opacity-50"
                          >
                            <FolderOpen className="h-3.5 w-3.5" />
                            {moduleT('chatMigration.openTarget')}
                          </button>
                          {mapping.status === 'broken' && (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => setPendingRepair(mapping)}
                              className="inline-flex items-center gap-1 rounded-lg bg-[var(--brand-green)] px-2 py-1 text-xs text-white hover:opacity-90 disabled:opacity-50"
                            >
                              <Wrench className="h-3.5 w-3.5" />
                              {moduleT('chatMigration.repair')}
                            </button>
                          )}
                          {mapping.status === 'active' && (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() => setPendingRestore(mapping)}
                              className="inline-flex items-center gap-1 rounded-lg border border-[var(--border-color)] px-2 py-1 text-xs text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] disabled:opacity-50"
                            >
                              <RefreshCw className="h-3.5 w-3.5" />
                              {moduleT('chatMigration.restore')}
                            </button>
                          )}
                        </div>
                      </div>
                    </div>
                  ))}
                </section>
              )}
            </>
          )}
        </div>
      </ModuleCard>

      <ConfirmDialog
        isOpen={pendingMigrate !== null}
        onCancel={() => setPendingMigrate(null)}
        onConfirm={() => void executeMigrate()}
        title={moduleT('chatMigration.confirmMigrate')}
        description={pendingMigrate ? moduleT('chatMigration.confirmMigrateDesc', {
          source: pendingMigrate.root.path,
          target: joinWindowsPath(pendingMigrate.targetParent, baseName(pendingMigrate.root.path)),
        }) : ''}
        warning={moduleT('chatMigration.migrateWarning')}
        confirmText={moduleT('chatMigration.confirmMigrateButton')}
        isDanger
      />

      <ConfirmDialog
        isOpen={pendingRestore !== null}
        onCancel={() => setPendingRestore(null)}
        onConfirm={() => void executeRestore()}
        title={moduleT('chatMigration.confirmRestore')}
        description={pendingRestore ? moduleT('chatMigration.confirmRestoreDesc', {
          original: pendingRestore.originalPath,
          target: pendingRestore.targetPath,
        }) : ''}
        warning={moduleT('chatMigration.restoreWarning')}
        confirmText={moduleT('chatMigration.confirmRestoreButton')}
        isDanger
      />

      <ConfirmDialog
        isOpen={pendingRepair !== null}
        onCancel={() => setPendingRepair(null)}
        onConfirm={() => void executeRepair()}
        title={moduleT('chatMigration.confirmRepair')}
        description={pendingRepair ? moduleT('chatMigration.confirmRepairDesc', {
          original: pendingRepair.originalPath,
          target: pendingRepair.targetPath,
        }) : ''}
        warning={moduleT('chatMigration.repairWarning')}
        confirmText={moduleT('chatMigration.confirmRepairButton')}
      />
    </>
  );
}

export default ChatMigrationModule;
