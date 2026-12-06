export interface OverlayStockRow {
  id: string;
  stats: string[];
  align: 'center';
  gap: number;
  offset: { x: number; y: number };
}

export const OVERLAY_STOCK_ROWS: ReadonlyArray<OverlayStockRow>;
export const OVERLAY_STOCK_STATS: readonly string[];
