// ============================================================================
// 聊天记录迁移 API（微信 / QQ）
// ============================================================================

import { invoke } from '@tauri-apps/api/core';
import type {
  ChatDataRoot,
  ChatMigrationInfo,
  ChatMigrationOutcome,
} from '../types/chatMigration';

/** 扫描可迁移的微信 / QQ 数据根（含是否已是映射、占用大小）。 */
export async function scanChatDataRoots(): Promise<ChatDataRoot[]> {
  return invoke<ChatDataRoot[]>('scan_chat_data_roots');
}

/** 读取迁移映射记录，并实时计算每条记录当前的状态。 */
export async function listChatMigrations(): Promise<ChatMigrationInfo[]> {
  return invoke<ChatMigrationInfo[]>('list_chat_migrations');
}

/**
 * 把数据根迁移到目标文件夹（新目录 = 目标文件夹 + 原目录名）。
 * 原位置保留指向新目录的目录联接，聊天软件无需改配置。
 */
export async function migrateChatData(
  sourcePath: string,
  targetParent: string,
): Promise<ChatMigrationOutcome> {
  return invoke<ChatMigrationOutcome>('migrate_chat_data', {
    request: { sourcePath, targetParent },
  });
}

/** 把已迁移的数据迁回原盘。 */
export async function restoreChatMigration(mappingId: string): Promise<ChatMigrationOutcome> {
  return invoke<ChatMigrationOutcome>('restore_chat_migration', { mappingId });
}

/** 修复指向迁移后目录的映射（映射丢失或原位置只有空目录时重建）。 */
export async function repairChatMapping(mappingId: string): Promise<void> {
  return invoke<void>('repair_chat_mapping', { mappingId });
}

/** 请求取消当前迁移 / 迁回（复制阶段生效，原数据保持不变）。 */
export async function cancelChatMigration(): Promise<void> {
  return invoke<void>('cancel_chat_migration');
}
