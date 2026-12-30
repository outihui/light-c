// ============================================================================
// 聊天记录迁移（微信 / QQ）相关类型
//
// 迁移后原位置保留一个指向新目录的目录联接，QQ / 微信仍按原路径读写，
// 聊天记录照常查看。这里只描述前后端交换的数据形状，业务规则都在 Rust 侧。
// ============================================================================

export type ChatAppKind = 'wechat' | 'qq';

export type ChatDataStructure =
  | 'wechat_legacy'
  | 'wechat_v4'
  | 'wechat_mixed'
  | 'qq_legacy'
  | 'qq_nt'
  | 'qq_mixed'
  | 'unknown';

/** 一个可迁移的聊天数据根（微信数据根 / QQ 数据根 / nt_qq 数据根）。 */
export interface ChatDataRoot {
  app: ChatAppKind;
  path: string;
  structure: ChatDataStructure;
  fileCount: number;
  totalSize: number;
  /** 原位置已经是目录联接 / 符号链接（重解析点）。 */
  isJunction: boolean;
  junctionTarget: string | null;
  /** 是否由 LightC 登记过映射记录。 */
  mapped: boolean;
}

/** 映射记录本体（迁移 / 迁回成功时后端原样返回）。 */
export interface ChatMigrationMapping {
  id: string;
  app: ChatAppKind;
  originalPath: string;
  targetPath: string;
  createdAt: string;
  sizeBytes: number;
  fileCount: number;
}

export type ChatMigrationStatus = 'active' | 'broken' | 'conflict' | 'missing';

/** 映射列表项：存储字段 + 后端实时计算出的状态。 */
export interface ChatMigrationInfo extends ChatMigrationMapping {
  status: ChatMigrationStatus;
  statusDetail: string | null;
}

export interface ChatMigrationProgress {
  operation: 'migrate' | 'restore';
  /** copying | verifying | switching | cleaning */
  phase: string;
  processedBytes: number;
  totalBytes: number;
  processedFiles: number;
  totalFiles: number;
  currentPath: string;
}

export interface ChatMigrationOutcome {
  mapping: ChatMigrationMapping;
  cleanupWarning: string | null;
  durationMs: number;
}
