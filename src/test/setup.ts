import "@testing-library/jest-dom/vitest";

// jsdom doesn't implement modal dialogs.
HTMLDialogElement.prototype.showModal ??= function (this: HTMLDialogElement) {
  this.open = true;
};
