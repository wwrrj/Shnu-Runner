"""操场胶囊几何与变道的离线回归测试；不访问网络/账号。"""
import math
import unittest
import stadium_track as s


def distance(a, b):
    lat1, lon1, lat2, lon2 = map(math.radians, (*a, *b))
    h = math.sin((lat2-lat1)/2)**2 + math.cos(lat1)*math.cos(lat2)*math.sin((lon2-lon1)/2)**2
    return 2*s.EARTH_RADIUS_M*math.asin(min(1, math.sqrt(h)))


class StadiumTests(unittest.TestCase):
    def test_capsule_closed(self):
        for radius in (38.0, 40.5, 44.0):
            self.assertLess(distance(s.capsule_point(0, radius), s.capsule_point(s.REFERENCE_LAP_M, radius)), 1e-6)

    def test_joins_tangent_continuous(self):
        half = s.STRAIGHT_LENGTH_M/2
        arc = math.pi*s.REFERENCE_RADIUS_M
        for joint in (0, half, half+arc, half+arc+s.STRAIGHT_LENGTH_M, half+2*arc+s.STRAIGHT_LENGTH_M):
            a=s.to_local(s.capsule_point(joint-0.01, 40.5))
            b=s.to_local(s.capsule_point(joint, 40.5))
            c=s.to_local(s.capsule_point(joint+0.01, 40.5))
            u=(b[0]-a[0], b[1]-a[1]); v=(c[0]-b[0], c[1]-b[1])
            cosine=sum(x*y for x,y in zip(u,v))/(math.hypot(*u)*math.hypot(*v))
            self.assertGreater(cosine, .99999)

    def test_lane_changes_within_straights(self):
        half=s.STRAIGHT_LENGTH_M/2; arc=math.pi*s.REFERENCE_RADIUS_M
        for e in s.lane_schedule(s.REFERENCE_LAP_M*3):
            start=e['start_progress_m']%s.REFERENCE_LAP_M
            end=start+e['end_progress_m']-e['start_progress_m']
            self.assertTrue((0 <= start <= end <= half) or (half+arc <= start <= end <= half+arc+s.STRAIGHT_LENGTH_M))

    def test_lane_changes_smooth_and_bounded(self):
        changes=s.lane_schedule(1300)
        for i in range(13001):
            p=i*.1; r=s.radius_at(p,changes)
            self.assertTrue(s.MIN_RADIUS_M <= r <= s.MAX_RADIUS_M)
            self.assertLess(abs(s.radius_at(p+.01,changes)-r)/.01, .30)
        for e in changes:
            for p in (e['start_progress_m'], e['end_progress_m']):
                self.assertLess(abs(s.radius_at(p+.001,changes)-s.radius_at(p-.001,changes)), 1e-5)

    def test_laps_have_different_positions(self):
        changes=s.lane_schedule(1300)
        # 比较北弯同相位；前两圈至少相差 4m，不依赖 GPS 噪声制造圈间差异。
        phase=s.STRAIGHT_LENGTH_M/2+50
        self.assertGreater(abs(s.radius_at(phase,changes)-s.radius_at(phase+s.REFERENCE_LAP_M,changes)),4)

    def test_user_white_access_detours_south_before_joining(self):
        p4=(30.837584522231072,121.51314744255528)
        _,meta=s.build_stadium_section(p4,(30.837578,121.513171),1120,distance)
        access=meta['access_polyline_wgs84']
        # 用户白线要求入口后向南绕设施，不能从入口直连跑道中点。
        self.assertLess(min(p[0] for p in access),30.83736)
        self.assertGreater(len(access),20)
        self.assertLess(max(distance(a,b) for a,b in zip(access,access[1:])),9)
        self.assertLess(distance(access[-1],s.capsule_point(0,s.REFERENCE_RADIUS_M)),.001)

    def test_exact_budget_and_run_band(self):
        p4=(30.837584522231072,121.51314744255528)
        previous=(30.837578,121.513171)
        points,meta=s.build_stadium_section(p4,previous,1120,distance)
        self.assertAlmostEqual(sum(distance(a,b) for a,b in zip(points,points[1:])),1120,places=5)
        self.assertEqual(meta['completed_laps'],2)
        self.assertTrue(0 < meta['partial_lap_fraction'] < 1)
        for p in points[len(meta['access_polyline_wgs84'])-1:]:
            self.assertTrue(s.MIN_RADIUS_M <= s.band_radius(p) <= s.MAX_RADIUS_M)
        self.assertTrue(all(abs(e['lateral_shift_m'])>.5 for e in meta['lane_changes']))


if __name__=='__main__':
    unittest.main()
