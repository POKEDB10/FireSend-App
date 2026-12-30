import FireSendLogo from '../FireSendLogo.jsx';

export default function NarrowOverlay() {
  return (
    <div className="fs-narrow-overlay">
      <div className="fs-narrow-overlay__card">
        <div className="fs-narrow-overlay__icon">
          <FireSendLogo size={48} />
        </div>
        <h2 className="fs-narrow-overlay__title">This window is too narrow</h2>
        <p className="fs-narrow-overlay__message">
          Make it wider or maximize it to go on.
        </p>
      </div>
    </div>
  );
}
