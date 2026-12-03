// Serves the static app and adds headers to every response. Hugging Face refuses
// model downloads whose Referer is a workers.dev address, and the page needs no
// Referer anywhere, so none is sent.
export default {
  async fetch(request, env) {
    const response = await env.ASSETS.fetch(request);
    const headers = new Headers(response.headers);
    headers.set('Referrer-Policy', 'no-referrer');
    headers.set('X-Content-Type-Options', 'nosniff');
    const path = new URL(request.url).pathname;
    if (path.startsWith('/assets/')) {
      // Content-hashed file names: cache forever.
      headers.set('Cache-Control', 'public, max-age=31536000, immutable');
    } else if (!path.startsWith('/samples/')) {
      // The page itself: always revalidate, so a deploy shows up right away.
      headers.set('Cache-Control', 'no-cache');
    }
    return new Response(response.body, { status: response.status, statusText: response.statusText, headers });
  },
};
