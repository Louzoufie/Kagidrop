"use client";

import { useId, useRef, useState, type ChangeEvent, type DragEvent } from "react";
import { FolderOpen, Upload, X } from "lucide-react";
import { SecondaryButton } from "@/components/ui/primitives";
import {
  ACCEPTED_TYPES_LABEL,
  formatByteLimit,
  formatFileSize,
  type AcceptedFileType,
} from "@/lib/file-validation";

export interface ValidatedFileState {
  file: File;
  fileType: AcceptedFileType;
  cleanName: string;
  sizeBytes: number;
}

export interface DropzoneProps {
  maxUploadBytes: number;
  disabled: boolean;
  onFileSelected: (file: File) => void;
  onMultiFileRejected: () => void;
}

/**
 * Drag-and-drop deliverable zone paired with keyboard/pointer `Browse file` button (`WCAG 2.2 AA`).
 * Applies React Bits reactive brass border exclusively on active file drag-over.
 */
export function Dropzone({
  maxUploadBytes,
  disabled,
  onFileSelected,
  onMultiFileRejected,
}: DropzoneProps) {
  const inputId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);
  const [isDragActive, setIsDragActive] = useState(false);

  const activeCapLabel = formatByteLimit(maxUploadBytes);

  function isFileDrag(event: DragEvent<HTMLDivElement>): boolean {
    const types = event.dataTransfer?.types;
    return Boolean(types && Array.from(types).includes("Files"));
  }

  function handleBrowseClick() {
    if (disabled) return;
    inputRef.current?.click();
  }

  function handleInputChange(event: ChangeEvent<HTMLInputElement>) {
    const files = event.target.files;
    const selected = files?.[0];
    const count = files?.length ?? 0;
    event.target.value = "";
    if (disabled) return;
    if (count > 1) {
      onMultiFileRejected();
      return;
    }
    if (selected) {
      onFileSelected(selected);
    }
  }

  function handleDragEnter(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    event.stopPropagation();
    if (disabled || !isFileDrag(event)) return;
    dragDepthRef.current += 1;
    setIsDragActive(true);
  }

  function handleDragOver(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    event.stopPropagation();
    if (!disabled && isFileDrag(event) && event.dataTransfer) {
      event.dataTransfer.dropEffect = "copy";
    }
  }

  function handleDragLeave(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    event.stopPropagation();
    if (!isDragActive) return;
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) {
      setIsDragActive(false);
    }
  }

  function handleDrop(event: DragEvent<HTMLDivElement>) {
    event.preventDefault();
    event.stopPropagation();
    dragDepthRef.current = 0;
    setIsDragActive(false);
    if (disabled) return;
    const files = event.dataTransfer?.files;
    if (!files || files.length === 0) return;
    if (files.length > 1) {
      onMultiFileRejected();
      return;
    }
    onFileSelected(files[0]);
  }

  return (
    <div
      data-testid="dropzone"
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      className={`flex flex-col items-center gap-3 rounded-[12px] border border-dashed p-6 text-center transition-[border-color,background-color] duration-150 ${
        isDragActive
          ? "border-accent-brass bg-accent-brass-subtle/40"
          : "border-border-strong bg-bg-surface"
      } ${disabled ? "opacity-60" : ""}`}
    >
      <input
        id={inputId}
        ref={inputRef}
        type="file"
        tabIndex={-1}
        aria-hidden="true"
        disabled={disabled}
        accept=".png,.jpg,.jpeg,.webp,.zip,image/png,image/jpeg,image/webp,application/zip"
        onChange={handleInputChange}
        className="visually-hidden"
      />

      <div
        aria-hidden="true"
        className="inline-flex h-10 w-10 items-center justify-center rounded-[8px] border border-border-hairline bg-bg-raised text-accent-brass"
      >
        <Upload size={18} strokeWidth={1.5} aria-hidden="true" />
      </div>

      <div className="space-y-1">
        <p className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
          Drop an HD image or ZIP archive here
        </p>
        <p className="text-[13px] leading-[1.45] text-text-secondary">
          Accepted: {ACCEPTED_TYPES_LABEL} up to{" "}
          <span className="font-mono text-text-primary">{activeCapLabel}</span>{" "}
          (RAM-attested, zero disk spill)
        </p>
      </div>

      <SecondaryButton
        data-testid="browse-file-btn"
        disabled={disabled}
        onClick={handleBrowseClick}
      >
        <FolderOpen size={16} strokeWidth={1.5} aria-hidden="true" />
        <span>Browse file</span>
      </SecondaryButton>
    </div>
  );
}

export interface SelectedFileChipProps {
  selected: ValidatedFileState;
  maxUploadBytes: number;
  disabled: boolean;
  onRemove: () => void;
}

/**
 * Validated deliverable summary chip with a 44x44px mobile-compliant `Remove` control.
 */
export function SelectedFileChip({
  selected,
  maxUploadBytes,
  disabled,
  onRemove,
}: SelectedFileChipProps) {
  const activeCapLabel = formatByteLimit(maxUploadBytes);

  return (
    <div
      data-testid="selected-file-chip"
      className="flex flex-col gap-3 rounded-[8px] border border-border-hairline bg-bg-surface px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
    >
      <div className="flex min-w-0 items-center gap-3">
        <span className="shrink-0 rounded-[4px] border border-status-warning-border bg-accent-brass-subtle px-2 py-1 font-mono text-[12px] font-medium uppercase leading-none text-accent-brass">
          {selected.fileType}
        </span>
        <div className="min-w-0 flex-1">
          <p
            className="truncate text-[14px] font-medium leading-[1.35] text-text-primary"
            title={selected.cleanName}
          >
            {selected.cleanName}
          </p>
          <p className="font-mono text-[12px] leading-[1.35] text-text-muted">
            {formatFileSize(selected.sizeBytes)} · Ready for zero-retention attestation
          </p>
        </div>
      </div>

      <div className="flex items-center justify-between gap-3 sm:justify-end">
        <span className="font-mono text-[12px] text-status-positive">
          Valid ≤ {activeCapLabel}
        </span>
        <SecondaryButton
          data-testid="remove-file-btn"
          disabled={disabled}
          aria-label={`Remove ${selected.cleanName}`}
          onClick={onRemove}
          className="px-3"
        >
          <X size={16} strokeWidth={1.5} aria-hidden="true" />
          <span>Remove</span>
        </SecondaryButton>
      </div>
    </div>
  );
}
