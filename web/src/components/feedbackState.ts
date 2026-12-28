import type { FeedbackDelivery, FeedbackReceipt } from '../desktop';

// 查询码用于手动查回；只有当次成功回包允许显示详情和更新结果。
export type FeedbackTracking = {
  code: string;
  current?: FeedbackDelivery;
  stale?: 'status' | 'result';
};
export type DeliveryRecord = Pick<FeedbackDelivery, 'code' | 'state'>;
export const validFeedbackCode = (code: string) => /^FB1-[A-Za-z0-9_-]{43}$/.test(code);
export const feedbackStatuses = {
  received: '已收到', reviewing: '审核中', working: '处理中', resolved: '已解决', open: '仍有问题', closed: '已关闭',
} as const;

export function verifiedReceipt({ code, current }: FeedbackTracking) {
  const r = current?.receipt;
  return current?.state === 'sent' && current.code === code && validFeedbackCode(code) &&
    r?.ok === true && r.product === 'switch' && /^CS-[A-Za-z0-9_-]{16}$/.test(r.id)
    && Object.hasOwn(feedbackStatuses, r.status) && !/FB1-/i.test(r.message) ? r : undefined;
}

export function checkedTracking(delivery: FeedbackDelivery, code: string,
  intended?: { id: FeedbackReceipt['id']; result: 'resolved' | 'open' }): FeedbackTracking {
  const next = { code, current: delivery };
  const receipt = verifiedReceipt(next);
  // 相同内容可能只返回一张已有凭条，并不代表查到了最新进度。
  if (!validFeedbackCode(code) || delivery.code !== code || !['sent', 'pending', 'not_found'].includes(delivery.state)
    || (delivery.receipt && !receipt) || (intended && (!receipt || receipt.id !== intended.id || receipt.status !== intended.result))) {
    throw new Error('回执与本次操作不符，请用原码重新查询。');
  }
  return next;
}

export function canRetryDelivery(previous: DeliveryRecord | undefined, track: FeedbackTracking) {
  return previous?.state === 'not_found' && previous.code === track.code && track.current?.code === track.code
    && track.current.state === 'not_found' && track.current.retryable === true;
}

export function trackingHint(stale: FeedbackTracking['stale']) {
  if (stale === 'result') return '处理结果尚未确认，请用原码手动查询进度。';
  if (stale === 'status') return '最新进度未核实，请用原码手动查询进度。';
  return '';
}

export function progressHint(track: FeedbackTracking) {
  if (track.stale) return trackingHint(track.stale);
  const receipt = verifiedReceipt(track);
  if (receipt) return '本次回执：' + feedbackStatuses[receipt.status] + '。';
  if (track.current?.state === 'pending') return '尚未确认送达，请先用原码手动查询进度。';
  if (track.current?.state === 'not_found') return '原码未查到记录。';
  if (track.current?.state === 'sent') return '已有本机凭条，请用原码查询最新进度。';
  return '';
}

export function writingHint(previous: DeliveryRecord | undefined, track: FeedbackTracking) {
  if (!previous) return '';
  if (previous.state === 'pending') return '尚未确认送达，请先用原码查询进度，不要重复提交。';
  if (previous.code === track.code && track.stale) return trackingHint(track.stale);
  if (previous.state === 'sent') return '此份反馈已有回执，可在「查询进度」核实最新状态。';
  return canRetryDelivery(previous, track) ? '原码未查到记录，请先核对原文再决定是否重试。'
    : '原码未查到记录，请用原码重新查询并核对预览。';
}

export const safeFeedbackMessage = (text: string) => text.replace(/FB1-[A-Za-z0-9_-]{12,}/gi, '【已隐藏查询码】');
