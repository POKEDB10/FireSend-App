// A person's own picture behind the lists: made small enough to be kept in the theme. It never leaves this PC.
const LONG_SIDE = 1600;
const MAX_LENGTH = 700_000;

export async function readPicture(file) {
  const address = URL.createObjectURL(file);
  try {
    const image = new Image();
    image.src = address;
    await image.decode();
    for (let size = LONG_SIDE; size >= 400; size *= 0.75) {
      const scale = Math.min(1, size / Math.max(image.naturalWidth, image.naturalHeight));
      const canvas = document.createElement('canvas');
      canvas.width = Math.max(1, Math.round(image.naturalWidth * scale));
      canvas.height = Math.max(1, Math.round(image.naturalHeight * scale));
      canvas.getContext('2d').drawImage(image, 0, 0, canvas.width, canvas.height);
      const data = canvas.toDataURL('image/webp', 0.8);
      if (data.length <= MAX_LENGTH) return data;
    }
    throw new Error('too large');
  } catch (err) {
    throw new Error(err.message === 'too large' ? 'This picture is too large to keep.' : 'FireSend cannot read this file as a picture.', { cause: err });
  } finally {
    URL.revokeObjectURL(address);
  }
}
