import { showConfirmModal } from './modal-dialog.ts';

/** Arc Power-styled confirmation used before a clip is permanently removed. */
export function showRecordingClipDeleteConfirm(fileName: string): Promise<boolean> {
  return showConfirmModal({
    eyebrow: 'Clip library',
    title: 'Delete clip?',
    titleId: 'recording-delete-title',
    subtitle: fileName,
    subtitleClass: 'recording-delete-file',
    subtitleTitle: fileName,
    body: 'This removes the saved video from your capture folder. This action cannot be undone.',
    confirmLabel: 'Delete',
    confirmClass: 'btn btn-danger',
    modalClass: 'recording-delete-modal',
  });
}
