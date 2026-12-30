import { memo } from 'react';
import logoSrc from '../assets/logo.png';

/**
 * FireSend brand logo — renders the fire+arrow logo image at the specified size.
 * Memoized so it never re-renders unless size/className actually change.
 */
const FireSendLogo = memo(function FireSendLogo({ size = 28, className = '', style = {}, title }) {
  return (
    <img
      src={logoSrc}
      alt="FireSend"
      title={title}
      width={size}
      height={size}
      className={className}
      draggable={false}
      style={{
        display: 'block',
        flexShrink: 0,
        borderRadius: size > 32 ? 10 : 6,
        objectFit: 'contain',
        ...style,
      }}
    />
  );
});

export default FireSendLogo;
