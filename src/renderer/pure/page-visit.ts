// Arc Power - page visit liveness (pure, DOM-free).
//
// Pages that start async work in render() must not write into a tree the
// router already detached. A visit is identified by a monotonically
// increasing generation; leave() (or a newer render) bumps it, so an old
// continuation observes alive() === false and stops before touching the DOM
// or showing a toast.

/** True only while `visit` is still the newest visit AND the container the
 *  visit rendered into is attached to the document. */
export function pageVisitIsAlive(visit: number, currentVisit: number, containerConnected: boolean): boolean {
  return visit === currentVisit && containerConnected;
}
