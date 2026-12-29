import { showConfirmModal } from './modal-dialog.ts';

/** Confirm removal of a downloaded Intel installer without implying driver uninstall. */
export function showIntelDriverDownloadDeleteConfirm(version: string): Promise<boolean> {
  return showConfirmModal({
    title: 'Delete downloaded Intel driver file?',
    titleId: 'intel-driver-download-delete-title',
    subtitle: `Intel Graphics Driver ${version}`,
    body: 'Deletes the downloaded installer file permanently. It does not uninstall the driver installed on your PC.',
    bodyId: 'intel-driver-download-delete-description',
    describedById: 'intel-driver-download-delete-description',
    confirmLabel: 'Delete Downloaded File',
    confirmClass: 'btn btn-danger',
    modalClass: 'intel-driver-download-delete-dialog',
  });
}
